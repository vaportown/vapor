// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An ordinary restart needs idle evidence from the service it will interrupt.
use crate::client::{DAEMON_URL_ENV, DEFAULT_DAEMON_URL, DaemonEndpoint, managed_service_get};
use serde::Deserialize;

use vapor_os::service::{ManagedService, managed_service};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Counters {
    live_sessions: Option<u32>,
    running_jobs: Option<u32>,
}

#[derive(Deserialize)]
struct Task {
    state: vapor_proto::TaskState,
    id: String,
    title: String,
}

#[derive(Deserialize)]
struct LeaseCount {
    leases: Vec<serde::de::IgnoredAny>,
}

async fn get<T: serde::de::DeserializeOwned>(
    endpoint: &DaemonEndpoint,
    pid: u32,
    route: &str,
) -> Result<Option<T>, String> {
    let response = managed_service_get(endpoint, pid, route).await?;
    Ok((response.status == 200)
        .then(|| serde_json::from_slice(&response.body).ok())
        .flatten())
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

async fn inspect_activity(endpoint: &DaemonEndpoint, pid: u32) -> Result<(), String> {
    let counts = get::<Counters>(endpoint, pid, "/v2/meta")
        .await?
        .unwrap_or_default();
    if counts.live_sessions == Some(0) && counts.running_jobs == Some(0) {
        return Ok(());
    }
    let tasks = get::<Vec<Task>>(endpoint, pid, "/v1/tasks")
        .await?
        .map(|tasks| {
            tasks
                .into_iter()
                .filter(|task| crate::update_cli::is_live(task.state))
                .collect::<Vec<_>>()
        });
    let mut observed_sessions = tasks.as_ref().map(Vec::len);
    let mut sessions = counts.live_sessions.map(|n| n as usize);
    if sessions.is_none() {
        let leases = get::<LeaseCount>(endpoint, pid, "/v1/snapshot")
            .await?
            .map(|snapshot| snapshot.leases.len());
        sessions = observed_sessions
            .zip(leases)
            .map(|(tasks, leases)| tasks.max(leases));
        observed_sessions = observed_sessions.max(leases);
    }
    let mut reasons = Vec::new();
    match sessions {
        Some(0) => (),
        Some(n) => reasons.push(format!("{n} session(s) are running")),
        None => match observed_sessions {
            Some(n) if n > 0 => reasons.push(format!("at least {n} session(s) are running")),
            _ => reasons.push("the live session count is unknown".into()),
        },
    }
    match counts.running_jobs {
        Some(0) => (),
        Some(n) => reasons.push(format!("{n} trigger run(s) or landing(s) are in progress")),
        None => reasons.push("the running job count is unknown".into()),
    }
    if reasons.is_empty() {
        return Ok(());
    }
    let mut message = reasons.join(" and ");
    for task in tasks.into_iter().flatten() {
        let label = |text: &str| text.chars().filter(|c| !c.is_control()).collect::<String>();
        message.push_str(&format!("\n  {}  {}", label(&task.id), label(&task.title)));
    }
    Err(message)
}

pub(super) async fn requested_action(force: bool) -> Result<ServiceAction, String> {
    match restart_activity().await {
        Ok(action) => Ok(action),
        Err(reason) if force => {
            eprintln!(
                "warning: {reason}. Restarting vapord pauses leases and supervision and interrupts trigger runs and landings."
            );
            Ok(ServiceAction::ForceRestart)
        }
        Err(reason) => Err(format!(
            "{reason}. Run `vapor daemon restart --force` to restart vapord anyway."
        )),
    }
}
