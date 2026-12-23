// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An ordinary restart needs idle evidence from the service it will interrupt.
use crate::client::{DAEMON_URL_ENV, DEFAULT_DAEMON_URL, DaemonEndpoint, managed_service_get};
use serde::Deserialize;

use vapor_os::service::{ManagedService, managed_service};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Counters {
    running_jobs: Option<u32>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ServiceAction {
    Start,
    Restart(u32),
    ForceRestart,
}

async fn restart_activity() -> Result<ServiceAction, String> {
    let ManagedService::Running(pid) = managed_service()? else {
        return Ok(ServiceAction::Start);
    };
    let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.into());
    let endpoint =
        DaemonEndpoint::parse(&url).map_err(|_| "could not verify the local service endpoint")?;
    inspect_activity(&endpoint, pid).await?;
    if managed_service()? != ManagedService::Running(pid) {
        return Err("could not verify the same local service after reading activity".into());
    }
    Ok(ServiceAction::Restart(pid))
}

/// Sessions keep running through a restart, so only the daemon's own jobs hold it back:
/// turns of managers and landings that are being advanced.
async fn inspect_activity(endpoint: &DaemonEndpoint, pid: u32) -> Result<(), String> {
    let response = managed_service_get(endpoint, pid, "/v2/meta").await?;
    let counts = (response.status == 200)
        .then(|| serde_json::from_slice::<Counters>(&response.body).ok())
        .flatten()
        .unwrap_or_default();
    match counts.running_jobs {
        Some(0) => Ok(()),
        Some(n) => Err(format!("{n} job(s) are in progress")),
        None => Err("the running job count is unknown".into()),
    }
}

pub(super) async fn requested_action(force: bool) -> Result<ServiceAction, String> {
    match restart_activity().await {
        Ok(action) => Ok(action),
        Err(reason) if force => {
            eprintln!("warning: {reason}. Restarting vapord interrupts them.");
            Ok(ServiceAction::ForceRestart)
        }
        Err(reason) => Err(format!(
            "{reason}. Run `vapor daemon restart --force` to restart vapord anyway."
        )),
    }
}
