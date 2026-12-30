// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An ordinary restart needs idle evidence from the service it will interrupt.
use crate::client::{
    DAEMON_URL_ENV, DEFAULT_DAEMON_URL, DaemonEndpoint, managed_service_get, unverified_service,
};
use serde::Deserialize;
use std::time::Duration;

use vapor_events::{Feature, RESTART_IN_PLACE_FEATURE};
use vapor_os::service::{ManagedService, Program, managed_service};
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
    #[serde(default)]
    features: Vec<Feature>,
}

impl Meta {
    fn restart(&self, program: Program, force: bool) -> ServiceAction {
        let listed = |feature: &Feature| feature.name == RESTART_IN_PLACE_FEATURE;
        let in_place = self.features.iter().any(listed);
        ServiceAction::Restart {
            program,
            in_place,
            force,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ServiceAction {
    Start,
    /// Restart this daemon. It may be able to start its command again itself. Only with `force`
    /// is another one restarted that the service runs by then.
    Restart {
        program: Program,
        in_place: bool,
        force: bool,
    },
    ForceRestart,
}

async fn restart_activity(force: bool) -> Result<ServiceAction, String> {
    let ManagedService::Running(program) = managed_service()? else {
        return Ok(ServiceAction::Start);
    };
    let url = std::env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.into());
    let endpoint =
        DaemonEndpoint::parse(&url).map_err(|_| "could not verify the local service endpoint")?;
    let meta = meta(&endpoint, program.pid).await?;
    let action = meta.restart(program, force);
    if let Err(reason) = inspect_activity(&meta) {
        // Such a daemon answers, and doesn't need launchd to end it.
        let ServiceAction::Restart { in_place: true, .. } = action else {
            return Err(reason);
        };
        if !force {
            return Err(reason);
        }
        warn(&reason);
    }
    if managed_service()? != ManagedService::Running(program) {
        return Err("could not verify the same local service after reading activity".into());
    }
    Ok(action)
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

fn warn(reason: &str) {
    eprintln!("warning: {reason}. Restarting vapord interrupts them.");
}

pub(super) async fn requested_action(force: bool) -> Result<ServiceAction, String> {
    match restart_activity(force).await {
        Ok(action) => Ok(action),
        Err(reason) if force => {
            warn(&reason);
            Ok(ServiceAction::ForceRestart)
        }
        Err(reason) => Err(unless_forced(&reason)),
    }
}

/// Starts the updated daemon in the place of one with the version `old`, which runs on after an
/// update for as long as it has work to do. This waits until that work is done or the person
/// presses Enter. An error says what to do.
pub(crate) async fn replace(endpoint: &DaemonEndpoint, old: &Version) -> Result<(), String> {
    let (mut waited, mut now) = (false, false);
    loop {
        let (program, meta) = service_at(endpoint).await?;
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
            return super::restart_service(meta.restart(program, false), false).map_err(|why| {
                let why = why.trim_end_matches('.');
                format!("The service didn't restart: {why}. Run `vapor daemon restart`.")
            });
        }
        if !std::mem::replace(&mut waited, true) {
            // An Enter from before the question can't be the answer.
            while enter_within(Duration::ZERO).map_err(|error| error.to_string())? {}
            println!(
                "A mission or a pull request is being worked on. Vapor restarts its service when \
                 that is done.\nPress Enter to restart it now."
            );
        }
        now = enter_within(LOOK_AGAIN).map_err(|error| error.to_string())?;
    }
}

/// What the service runs and says about itself, if it is the daemon at this address.
async fn service_at(endpoint: &DaemonEndpoint) -> Result<(Program, Meta), String> {
    let elsewhere = || {
        format!(
            "{OLDER}, and Vapor's service didn't start it. Stop that `vapord`, then start it again."
        )
    };
    let Ok(ManagedService::Running(program)) = managed_service() else {
        return Err(elsewhere());
    };
    let mut said = meta(endpoint, program.pid).await;
    for _ in 0..20 {
        // Whose connection it is shows only once a busy daemon has picked it up.
        if said.as_ref().err() != Some(&unverified_service()) {
            break;
        }
        said = meta(endpoint, program.pid).await;
    }
    match said {
        Ok(meta) => Ok((program, meta)),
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
