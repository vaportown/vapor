// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Carries out only work already recorded by the mission actor at level on.
//! A missing acknowledgement after a keyed dispatch goes through observation.

#[path = "mission_browser.rs"]
mod browser;
#[path = "mission_digest.rs"]
pub(crate) mod digest;
enum Read {
    Browser(vapor_store::mission_effects::browser::BrowserDispatch),
    Digest(MissionEffect),
    Observe(vapor_store::mission_effects::summary_policy::Pending),
}

use crate::state::{DaemonState, Keyed};
use std::{path::Path, sync::Arc};
use vapor_proto::{DispatchRequest, HostId, ProjectInfo, TaskState};
use vapor_store::{
    VaporStore,
    mission_effects::{LaunchRefusal, MissionEffect},
};

pub(super) async fn round(
    state: &DaemonState,
    db: &VaporStore,
    boot: u64,
    reads: &mut tokio::task::JoinSet<Result<bool, String>>,
) -> Result<bool, String> {
    while let Some(done) = reads.try_join_next() {
        done.map_err(|e| e.to_string())??;
    }
    let slots = 2u32.saturating_sub(reads.len() as u32);
    let at = DaemonState::now_secs();
    let store = db.clone();
    let (observed, planned, stops, calls) = crate::blocking::run(move || -> Result<_, String> {
        let changed = store.observe_mission_prompts(false, at)?
            + store.observe_mission_sessions(boot, at)?
            + store.fire_mission_timers(at)?;
        Ok((
            changed,
            store.planned_mission_effects_at(16, at)?,
            store.claim_idle_stops(at)?,
            store
                .ready_mission_reads(slots, at)?
                .into_iter()
                .filter_map(|e| {
                    if e.command == "turn.summarize@1" {
                        store
                            .claim_digest(&e, at)
                            .map(|claimed| claimed.then_some(Read::Digest(e)))
                            .transpose()
                    } else {
                        store
                            .claim_browser_read(&e, at)
                            .map(|call| call.map(Read::Browser))
                            .transpose()
                    }
                })
                .collect::<Result<Vec<_>, _>>()?,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut progress = observed > 0 || !stops.is_empty() || !calls.is_empty();
    let mut calls = calls;
    if calls.len() < slots as usize {
        let store = db.clone();
        if let Some(p) = crate::blocking::run(move || store.pending_summary_policy(at))
            .await
            .map_err(|e| e.to_string())??
        {
            calls.push(Read::Observe(p));
            progress = true;
        }
    }
    for call in calls {
        match call {
            Read::Observe(p) => {
                reads.spawn(crate::prompt_history::summary_policy::run(
                    state.clone(),
                    db.clone(),
                    p,
                ));
            }
            Read::Browser(call) => {
                reads.spawn(browser::run(db.clone(), call));
            }
            Read::Digest(effect) => {
                reads.spawn(digest::run(state.clone(), db.clone(), effect));
            }
        }
    }
    for (id, seen) in stops {
        let _ = state.close_task(&id, Some(seen)).await;
    }
    for effect in planned {
        match effect.command.as_str() {
            "session.prompt@1" => {
                let store = db.clone();
                progress |= crate::blocking::run(move || store.start_mission_prompt(&effect, at))
                    .await
                    .map_err(|e| e.to_string())??;
            }
            "session.start@1" => {
                launch(state, db, effect, at).await?;
                progress = true;
            }
            "session.stop@1" => {
                progress |= stop(state, db, effect, at).await?;
            }
            _ => {}
        }
    }
    Ok(progress)
}

async fn launch(
    state: &DaemonState,
    db: &VaporStore,
    effect: MissionEffect,
    at: u64,
) -> Result<(), String> {
    let args = &effect.args;
    let prompt = if args["prompt"]["from"] == "mission" {
        effect.initial_prompt.as_ref()
    } else {
        args.get("prompt")
    };
    let prompt = prompt
        .and_then(|p| p["text"].as_str())
        .filter(|s| !s.trim().is_empty());
    let provider = args
        .get("harness")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose();
    let unsupported = ["model", "effort", "ultra", "permissions", "continue"]
        .iter()
        .any(|k| args.get(*k).is_some());
    let refusal = if prompt.is_none() {
        LaunchRefusal::Reference
    } else if unsupported || provider.is_err() {
        LaunchRefusal::Invalid
    } else {
        LaunchRefusal::Dispatch
    };
    let req = match (prompt, provider, &effect.target) {
        (Some(prompt), Ok(provider), Some(id)) if !unsupported => {
            let req = DispatchRequest {
                prompt: prompt.to_owned(),
                provider,
                project: args["project"]
                    .as_str()
                    .or(effect.project.as_deref())
                    .map(|p| p.strip_prefix("project/").unwrap_or(p))
                    .map(str::to_owned),
                cwd: args["cwd"].as_str().map(str::to_owned),
                host_id: Some(state.host_id().clone()),
            };
            let home = state.effective_home_dir();
            let host = state.host_id().clone();
            let requested_project =
                req.project.is_some() || vapor_core::extract_at_project(prompt).0.is_some();
            let callback_effect = effect.clone();
            let store = db.clone();
            let keyed = Keyed {
                id: id.to_owned(),
                facets: Default::default(),
                fixed_route: true,
                record: Arc::new(move |task, projects| {
                    let at = DaemonState::now_secs();
                    // The dispatcher has now resolved the explicit project, cwd,
                    // @mention or prompt words against this host's own catalogue.
                    if !verified_project(
                        &task.project,
                        Path::new(&task.cwd),
                        projects,
                        &host,
                        &home,
                        requested_project,
                    ) {
                        store.refuse_unstarted_launch(
                            &callback_effect,
                            LaunchRefusal::Settings,
                            at,
                        )?;
                        return Ok(false);
                    }
                    let project = format!("project/{}", task.project);
                    let Some(policy) = launch_policy(&store, Some(&project))? else {
                        store.refuse_unstarted_launch(
                            &callback_effect,
                            LaunchRefusal::Settings,
                            at,
                        )?;
                        return Ok(false);
                    };
                    store.record_mission_launch(&callback_effect, task, &policy, at)
                }),
            };
            Some((req, keyed))
        }
        _ => None,
    };
    if let Some((req, keyed)) = req
        && state.dispatch_keyed(req, None, Some(&keyed)).await.is_ok()
    {
        return Ok(());
    }
    let store = db.clone();
    crate::blocking::run(move || store.refuse_unstarted_launch(&effect, refusal, at))
        .await
        .map_err(|e| e.to_string())??;
    Ok(())
}

fn verified_project(
    project: &str,
    cwd: &Path,
    catalogue: &[ProjectInfo],
    host: &HostId,
    home: &Path,
    requested: bool,
) -> bool {
    let Ok(dir) = cwd.canonicalize() else {
        return false;
    };
    if !dir.is_dir() {
        return false;
    }
    if let Some(known) = catalogue
        .iter()
        .find(|p| p.name == project && p.host_id.as_ref() == Some(host))
    {
        return Path::new(&known.path)
            .canonicalize()
            .is_ok_and(|p| p == dir);
    }
    // The unscoped normal fallback has a fixed project name and directory.
    // A missing named project can also fall back to home but cannot use this path.
    !requested && project == "scratch" && home.canonicalize().is_ok_and(|p| p == dir)
}

fn launch_policy(
    db: &VaporStore,
    project: Option<&str>,
) -> Result<Option<vapor_store::mission_effects::LaunchPolicy>, String> {
    Ok(resolve_launch_policy(
        db.mission_launch_definition(vapor_core::settings::MAX_DEFINITION_BYTES)?,
        project,
    ))
}

// Resolve the inherited limit with the same project and settings checks as dispatch.
// The approved limit is a ceiling on top of this policy, never a wider override.
pub(crate) fn preview_start_limit(
    definition: vapor_store::mission_effects::LaunchDefinition,
    project: Option<&str>,
) -> Option<u64> {
    let scoped = project.map(|p| format!("project/{}", p.strip_prefix("project/").unwrap_or(p)));
    let policy = resolve_launch_policy(definition, scoped.as_deref())?;
    Some(policy.starts_per_hour)
}

fn resolve_launch_policy(
    definition: vapor_store::mission_effects::LaunchDefinition,
    project: Option<&str>,
) -> Option<vapor_store::mission_effects::LaunchPolicy> {
    use vapor_core::settings::{Layers, resolve};
    use vapor_store::mission_effects::LaunchDefinition;
    use vapor_store::mission_effects::LaunchPolicy;
    let (hash, verified_bytes, document) = match definition {
        LaunchDefinition::Invalid => return None,
        LaunchDefinition::Missing => (None, 0, serde_json::Value::Null),
        LaunchDefinition::Present { hash, body } => {
            let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&body) else {
                return None;
            };
            if doc.get("vapor").and_then(|v| v.as_str())
                != Some(vapor_core::settings::DEFINITION_FORMAT)
                || doc.get("vocabulary").and_then(|v| v.as_u64()) != Some(1)
                || !doc.get("settings").is_some_and(|v| v.is_object())
                || doc.get("projects").is_some_and(|v| !v.is_object())
            {
                return None;
            }
            (Some(hash), body.len(), doc)
        }
    };
    let section = project.and_then(|id| document["projects"].get(id));
    if section.is_some_and(|p| !p.is_object() || p.get("settings").is_some_and(|s| !s.is_object()))
    {
        return None;
    }
    let project = section.and_then(|p| p.get("settings"));
    let built_in = serde_json::json!({"limits":{"max_parallel":1}});
    let resolved = resolve(&Layers {
        global: document.get("settings"),
        project,
        mission: Some(&built_in),
        ..Layers::default()
    });
    if !resolved.problems.is_empty() {
        return None;
    }
    let number = |path: &str| {
        resolved
            .value(path)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let pin = resolved.value("/route/pin");
    let named = |key: &str| pin.and_then(|p| p[key].as_str()).map(str::to_owned);
    Some(LaunchPolicy {
        global_head: hash,
        verified_bytes,
        max_parallel: number("/limits/max_parallel"),
        unattended: number("/limits/unattended"),
        starts_per_hour: number("/limits/starts_per_hour"),
        harness: named("harness"),
        model: named("model"),
    })
}

async fn stop(
    state: &DaemonState,
    db: &VaporStore,
    effect: MissionEffect,
    at: u64,
) -> Result<bool, String> {
    let Some(id) = effect.target.clone() else {
        return Ok(false);
    };
    let task = state.get_task(&id);
    let wait_for_turn = effect.args["mode"] == "turn_end";
    if wait_for_turn
        && task
            .as_ref()
            .is_some_and(|t| matches!(t.state, TaskState::Launching | TaskState::Working))
    {
        return Ok(false);
    }
    let close_now = task
        .as_ref()
        .is_some_and(|t| matches!(t.state, TaskState::Idle | TaskState::Waiting));
    let store = db.clone();
    if !crate::blocking::run(move || store.begin_mission_stop(&effect, close_now, at))
        .await
        .map_err(|e| e.to_string())??
    {
        return Ok(false);
    }
    if let Some(task) = task {
        if matches!(task.state, TaskState::Idle | TaskState::Waiting) {
            let _ = state.close_task(&id, Some(task.updated_at_secs)).await;
        } else if !wait_for_turn {
            let _ = state.stop_task(&id).await;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vapor_store::definitions::{GLOBAL_OWNER, NewDefinitionVersion};

    #[test]
    fn an_existing_malformed_scope_never_turns_into_the_default_launch_policy() {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        assert!(launch_policy(&db, None).unwrap().is_some());
        let mut revision = None;
        let mut good = vapor_core::settings::global_document(json!({}));
        good["projects"] = json!({"project/p":{"settings":{"limits":{"starts_per_hour":2}}}});
        for (body, expected) in [
            (json!([]), None),
            (
                json!({"vapor":"unrecognized","vocabulary":1,"settings":{}}),
                None,
            ),
            (
                json!({"vapor":vapor_core::settings::DEFINITION_FORMAT,"vocabulary":2,"settings":{}}),
                None,
            ),
            (
                json!({"vapor":vapor_core::settings::DEFINITION_FORMAT,"vocabulary":1,"settings":[]}),
                None,
            ),
            (
                json!({"vapor":vapor_core::settings::DEFINITION_FORMAT,"vocabulary":1,"settings":{},"projects":[]}),
                None,
            ),
            (
                json!({"vapor":vapor_core::settings::DEFINITION_FORMAT,"vocabulary":1,"settings":{},"projects":{"project/p":{"settings":false}}}),
                None,
            ),
            (good, Some(2)),
        ] {
            let bytes = vapor_core::settings::canonical_bytes(&body).unwrap();
            let head = db
                .definition_append(&NewDefinitionVersion {
                    owner: GLOBAL_OWNER,
                    expected_revision: revision,
                    body: &bytes,
                    author: "person",
                    author_session: None,
                    cause: "person",
                    reason: "synthetic",
                    diff: None,
                    decision: None,
                    created: 1,
                })
                .unwrap()
                .unwrap();
            revision = Some(head.revision);
            let policy = launch_policy(&db, Some("project/p")).unwrap();
            assert_eq!(
                policy.as_ref().map(|p| p.starts_per_hour),
                expected,
                "{body}"
            );
        }
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("p");
        std::fs::create_dir(&directory).unwrap();
        let host = HostId("fixture".into());
        let catalogue = [ProjectInfo {
            facet_id: String::new(),
            facets: Default::default(),
            name: "p".into(),
            path: directory.to_string_lossy().into_owned(),
            active_rex_session: false,
            host_id: Some(host.clone()),
            worktree_of: None,
        }];
        let chosen = vapor_core::resolve_dispatch_with_config(
            "fix p",
            None,
            None,
            None,
            &catalogue,
            &[],
            home.path().to_str().unwrap(),
            vapor_core::DEFAULT_MAX_PANES_PER_WINDOW,
            &vapor_core::RoutingConfig::default(),
        )
        .plan;
        assert_eq!(chosen.project, "p");
        assert!(verified_project(
            &chosen.project,
            Path::new(&chosen.cwd),
            &catalogue,
            &host,
            home.path(),
            false
        ));
        let project = format!("project/{}", chosen.project);
        assert_eq!(
            launch_policy(&db, Some(&project))
                .unwrap()
                .unwrap()
                .starts_per_hour,
            2
        );
        assert!(!verified_project(
            "unknown",
            home.path(),
            &catalogue,
            &host,
            home.path(),
            true
        ));
        assert!(!verified_project(
            "p",
            home.path(),
            &catalogue,
            &host,
            home.path(),
            true
        ));
        assert!(!verified_project(
            "p",
            &directory,
            &catalogue,
            &HostId("other".into()),
            home.path(),
            false
        ));
        assert!(verified_project(
            "scratch",
            home.path(),
            &catalogue,
            &host,
            home.path(),
            false
        ));
    }
    #[tokio::test]
    async fn the_keyed_dispatch_callback_applies_the_routed_projects_pin_before_spawning() {
        use vapor_store::mission_effects::CommandWriter;
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("src/pinned/.git")).unwrap();
        let rex = Arc::new(crate::trigger_runs::FakeRex::default());
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.path().to_owned())
            .with_host_id(HostId("fixture".into()))
            .with_rex_client(rex.clone());
        let store = state.vapor_store().unwrap();
        store.enable_mission_shadow("fixture").unwrap();
        store.enable_mission_effects().unwrap();
        let mut doc = vapor_core::settings::global_document(json!({}));
        doc["projects"] =
            json!({"project/pinned":{"settings":{"route":{"pin":{"harness":"codex"}}}}});
        let bytes = vapor_core::settings::canonical_bytes(&doc).unwrap();
        store
            .definition_append(&NewDefinitionVersion {
                owner: GLOBAL_OWNER,
                expected_revision: None,
                body: &bytes,
                author: "person",
                author_session: None,
                cause: "person",
                reason: "synthetic",
                diff: None,
                decision: None,
                created: 1,
            })
            .unwrap()
            .unwrap();
        for (id, prompt, extras) in [
            ("at", "@pinned fix the fixture", json!({})),
            ("word", "fix pinned", json!({})),
            (
                "cwd",
                "fix the fixture",
                json!({"cwd":home.path().join("src/pinned")}),
            ),
            (
                "missing",
                "fix the fixture",
                json!({"project":"project/missing"}),
            ),
        ] {
            let mut start = json!({"prompt":{"text":prompt},"harness":"claude"});
            start
                .as_object_mut()
                .unwrap()
                .extend(extras.as_object().unwrap().clone());
            let request = serde_json::from_value(json!({"request_id":id,"start":start})).unwrap();
            assert_eq!(
                store
                    .create_actor_mission(CommandWriter::Person, &request, 1)
                    .unwrap()
                    .status,
                201
            );
            assert!(
                round(&state, &store, 1, &mut tokio::task::JoinSet::new())
                    .await
                    .unwrap()
            );
            let receipt = store
                .mission_request("root", CommandWriter::Person, id)
                .unwrap();
            assert_eq!(
                receipt.body["effect"]["state"], "failed",
                "{id}: {receipt:?}"
            );
            assert_eq!(receipt.body["effect"]["reason"], "settings", "{id}");
        }
        assert!(rex.launched().is_empty());
    }
}
