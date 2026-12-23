// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An ordinary restart needs idle evidence from the service it will interrupt.
use crate::client::{
    DAEMON_URL_ENV, DEFAULT_DAEMON_URL, DaemonEndpoint, managed_service_get, unverified_service,
};
use serde::Deserialize;
use std::time::Duration;

use vapor_os::service::{ManagedService, managed_service};
use vapor_os::terminal_input::enter_within;
use vapor_update::version::Version;

/// How often to look whether a daemon that has work to do is done with it.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
const OLDER: &str = "The running daemon is older than this screen";
const UNKNOWN: &str = "the running job count is unknown";

/// What a daemon says about itself.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Meta {
    version: Option<String>,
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
    inspect_activity(&meta(&endpoint, pid).await?)?;
    if managed_service()? != ManagedService::Running(pid) {
        return Err("could not verify the same local service after reading activity".into());
    }
    Ok(ServiceAction::Restart(pid))
}

/// Asks the daemon at this address, if it is the process that the service runs.
async fn meta(endpoint: &DaemonEndpoint, pid: u32) -> Result<Meta, String> {
    let response = managed_service_get(endpoint, pid, "/v2/meta").await?;
    Ok((response.status == 200)
        .then(|| serde_json::from_slice(&response.body).ok())
        .flatten()
        .unwrap_or_default())
}

/// Sessions keep running through a restart, so only the daemon's own jobs hold it back:
/// turns of managers and landings that are being advanced.
fn inspect_activity(meta: &Meta) -> Result<(), String> {
    match meta.running_jobs {
        Some(0) => Ok(()),
        Some(n) => Err(format!("{n} job(s) are in progress")),
        None => Err(UNKNOWN.into()),
    }
}

fn unless_forced(reason: &str) -> String {
    format!("{reason}. Run `vapor daemon restart --force` to restart vapord anyway.")
}

pub(super) async fn requested_action(force: bool) -> Result<ServiceAction, String> {
    match restart_activity().await {
        Ok(action) => Ok(action),
        Err(reason) if force => {
            eprintln!("warning: {reason}. Restarting vapord interrupts them.");
            Ok(ServiceAction::ForceRestart)
        }
        Err(reason) => Err(unless_forced(&reason)),
    }
}

/// Starts the updated daemon in the place of one with the version `old`, which can run on for
/// days after an update: the system starts the new program only when the old one ends. It waits
/// until the daemon's own work is done or the person presses Enter. An error says what to do.
pub(crate) async fn replace(endpoint: &DaemonEndpoint, old: &Version) -> Result<(), String> {
    let (mut waited, mut now) = (false, false);
    loop {
        let (pid, meta) = match service_at(endpoint).await {
            Ok(found) => found,
            // Somebody else restarts it at this moment.
            Err(_) if waited => return Ok(()),
            Err(why) => return Err(why),
        };
        let running = meta.version.as_deref().and_then(Version::parse);
        if running.is_some_and(|running| running != *old) {
            return Ok(());
        }
        super::check_program()?;
        let next = next_version().await;
        if next.ok_or_else(|| format!("{OLDER}. Run `vapor daemon restart`."))? <= *old {
            return Err(format!(
                "{OLDER}, and Vapor's service starts that version again. Run `vapor daemon install`."
            ));
        }
        let jobs = meta.running_jobs.ok_or_else(|| unless_forced(UNKNOWN))?;
        if jobs == 0 || now {
            println!("Vapor was updated. Starting its new service. Your sessions go on.");
            return super::restart_service(ServiceAction::Restart(pid), false).map_err(|why| {
                let why = why.trim_end_matches('.');
                format!("The service didn't restart: {why}. Run `vapor daemon restart`.")
            });
        }
        if !std::mem::replace(&mut waited, true) {
            println!(
                "A mission or a pull request is being worked on. Vapor restarts its service when \
                 that is done.\nPress Enter to restart it now."
            );
        }
        now = enter_within(LOOK_AGAIN).map_err(|error| error.to_string())?;
    }
}

/// The service's process and what it says about itself, if it is the daemon at this address.
async fn service_at(endpoint: &DaemonEndpoint) -> Result<(u32, Meta), String> {
    let elsewhere = || {
        format!(
            "{OLDER}, and Vapor's service didn't start it. Stop that `vapord`, then start it again."
        )
    };
    let Ok(ManagedService::Running(pid)) = managed_service() else {
        return Err(elsewhere());
    };
    let mut said = meta(endpoint, pid).await;
    for _ in 0..20 {
        // Whose connection it is shows only once a busy daemon has picked it up.
        if said.as_ref().err() != Some(&unverified_service()) {
            break;
        }
        said = meta(endpoint, pid).await;
    }
    match said {
        Ok(meta) => Ok((pid, meta)),
        Err(why) if why == unverified_service() => Err(elsewhere()),
        Err(why) => Err(format!(
            "{OLDER}, and it doesn't answer: {why}. Run `vapor daemon restart`."
        )),
    }
}

/// The version of the program that the service starts next.
async fn next_version() -> Option<Version> {
    let service_file = crate::doctor::service_file(&super::resolve_home_dir().ok()?);
    let mut program = tokio::process::Command::new(super::service_program(&service_file)?);
    program.arg("--version").kill_on_drop(true);
    let said = tokio::time::timeout(Duration::from_secs(5), program.output()).await;
    let said = String::from_utf8(said.ok()?.ok()?.stdout).ok()?;
    Version::parse(said.split_whitespace().nth(1)?)
}
