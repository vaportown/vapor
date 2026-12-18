// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Follows the local event log on its own SQLite connection. When shadow mode is
//! off, no schema is opened and no reader is installed.

use crate::state::DaemonState;
use std::time::Duration;
use vapor_store::mission_shadow::{KernelLevel, ShadowWorker};

#[path = "mission_executor.rs"]
mod executor;
pub(crate) use executor::{
    digest::{generate, helper_receipt, qualified_helper},
    preview_start_limit,
};

pub(crate) fn start(state: &DaemonState) -> Result<Option<tokio::task::JoinHandle<()>>, String> {
    let level = KernelLevel::configured(&state.effective_home_dir());
    if level == KernelLevel::Off {
        return Ok(None);
    }
    let path = state
        .database_path()
        .ok_or("the shadow worker needs a persistent store")?;
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    db.enable_mission_shadow(&state.host_id().0)?;
    let mut worker = ShadowWorker::open(&path, &state.host_id().0)?;
    if level == KernelLevel::On {
        db.enable_mission_effects()?;
        if cfg!(feature = "mission-limit-preview")
            && std::env::var("VAPOR_MISSION_LIMIT_PREVIEW").as_deref() == Ok("1")
        {
            db.enable_mission_limit_edits()?;
        }
        worker.enable_command_steps();
    }
    let state = state.clone();
    let boot = DaemonState::now_secs();
    let mut restart = true;
    let mut head = state.event_log().follow();
    Ok(Some(crate::spawn_background(async move {
        let mut repair = Some(0);
        let mut reads = tokio::task::JoinSet::new();
        loop {
            let result = crate::blocking::run(move || {
                let round = (|| -> Result<bool, String> {
                    if let Some(after) = repair {
                        repair = worker.repair_batch(after)?;
                        // Route retained events only after all their legacy records have a stay.
                        if repair.is_some() {
                            return Ok(true);
                        }
                    }
                    let routed = worker.route_batch()?;
                    let stepped = worker.step_one()?;
                    Ok(repair.is_some() || routed > 0 || stepped)
                })();
                (worker, repair, round)
            })
            .await;
            let Ok((next, position, round)) = result else {
                break;
            };
            worker = next;
            repair = position;
            let round = match round {
                Ok(did_work) if level == KernelLevel::On && repair.is_none() => {
                    if restart {
                        let store = db.clone();
                        let observed = crate::blocking::run(move || {
                            store.observe_mission_prompts(true, DaemonState::now_secs())
                        })
                        .await
                        .map_err(|e| e.to_string())
                        .and_then(|result| result);
                        if let Ok(count) = observed {
                            restart = count >= 16;
                        }
                        observed.map(|_| true)
                    } else {
                        executor::round(&state, &db, boot, &mut reads)
                            .await
                            .map(|executed| executed || did_work)
                    }
                }
                other => other,
            };
            match round {
                Ok(true) => tokio::task::yield_now().await,
                Ok(false) => {
                    // First flush can admit mission.started without appending an event.
                    // Periodically drain it even when the event log is quiet.
                    tokio::select! {state=head.changed()=>if state.is_err(){break}, _=tokio::time::sleep(Duration::from_secs(1))=>{}}
                }
                Err(error) => {
                    eprintln!("vapord: mission shadow will retry: {error}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    })))
}
