// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Carries out only work already recorded by the mission actor at level on.
//! A missing acknowledgement after a keyed dispatch goes through observation.

use crate::state::{DaemonState, Keyed};
use std::sync::Arc;
use vapor_proto::{DispatchRequest, TaskState};
use vapor_store::{
    VaporStore,
    mission_effects::{LaunchRefusal, MissionEffect},
};

pub(super) async fn round(state: &DaemonState, db: &VaporStore, boot: u64) -> Result<bool, String> {
    let at = DaemonState::now_secs();
    let store = db.clone();
    let (observed, planned, stops) = crate::blocking::run(move || -> Result<_, String> {
        let changed = store.observe_mission_prompts(false, at)?
            + store.observe_mission_sessions(boot, at)?
            + store.fire_mission_timers(at)?;
        Ok((
            changed,
            store.planned_mission_effects_at(16, at)?,
            store.claim_idle_stops(at)?,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut progress = observed > 0 || !stops.is_empty();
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
                    .and_then(|p| p.strip_prefix("project/"))
                    .map(str::to_owned),
                cwd: args["cwd"].as_str().map(str::to_owned),
                host_id: Some(state.host_id().clone()),
            };
            let Some(policy) = launch_policy(db, &effect)? else {
                db.refuse_unstarted_launch(&effect, LaunchRefusal::Settings, at)?;
                return Ok(());
            };
            let callback_effect = effect.clone();
            let store = db.clone();
            let keyed = Keyed {
                id: id.to_owned(),
                facets: Default::default(),
                fixed_route: true,
                record: Arc::new(move |task| {
                    store.record_mission_launch(
                        &callback_effect,
                        task,
                        &policy,
                        DaemonState::now_secs(),
                    )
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

fn launch_policy(
    db: &VaporStore,
    effect: &MissionEffect,
) -> Result<Option<vapor_store::mission_effects::LaunchPolicy>, String> {
    use vapor_core::settings::{Layers, resolve};
    use vapor_store::mission_effects::LaunchDefinition;
    use vapor_store::mission_effects::LaunchPolicy;
    let (hash, verified_bytes, document) =
        match db.mission_launch_definition(vapor_core::settings::MAX_DEFINITION_BYTES)? {
            LaunchDefinition::Invalid => return Ok(None),
            LaunchDefinition::Missing => (None, 0, serde_json::Value::Null),
            LaunchDefinition::Present { hash, body } => {
                let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&body) else {
                    return Ok(None);
                };
                if doc.get("vapor").and_then(|v| v.as_str())
                    != Some(vapor_core::settings::DEFINITION_FORMAT)
                    || doc.get("vocabulary").and_then(|v| v.as_u64()) != Some(1)
                    || !doc.get("settings").is_some_and(|v| v.is_object())
                    || doc.get("projects").is_some_and(|v| !v.is_object())
                {
                    return Ok(None);
                }
                (Some(hash), body.len(), doc)
            }
        };
    let project = effect.args["project"]
        .as_str()
        .or(effect.project.as_deref());
    let section = project.and_then(|id| document["projects"].get(id));
    if section.is_some_and(|p| !p.is_object() || p.get("settings").is_some_and(|s| !s.is_object()))
    {
        return Ok(None);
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
        return Ok(None);
    }
    let number = |path: &str| {
        resolved
            .value(path)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let pin = resolved.value("/route/pin");
    let named = |key: &str| pin.and_then(|p| p[key].as_str()).map(str::to_owned);
    Ok(Some(LaunchPolicy {
        global_head: hash,
        verified_bytes,
        max_parallel: number("/limits/max_parallel"),
        unattended: number("/limits/unattended"),
        starts_per_hour: number("/limits/starts_per_hour"),
        harness: named("harness"),
        model: named("model"),
    }))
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
        let effect = MissionEffect {
            mission: "fixture".into(),
            key: "1:1.0".into(),
            command: "session.start@1".into(),
            args: json!({"prompt":{"text":"fixture"}}),
            target: Some("s_fixture".into()),
            started_at: None,
            initial_prompt: None,
            project: Some("project/p".into()),
        };
        assert!(launch_policy(&db, &effect).unwrap().is_some());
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
            let policy = launch_policy(&db, &effect).unwrap();
            assert_eq!(
                policy.as_ref().map(|p| p.starts_per_hour),
                expected,
                "{body}"
            );
        }
    }
}
