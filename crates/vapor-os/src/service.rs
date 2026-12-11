// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Identify the local OS service Vapor installs and manages.
use std::process::Command;

pub const LAUNCH_AGENT_LABEL: &str = "town.vapor.vapord";
pub const SYSTEMD_UNIT: &str = "vapord.service";

/// Parsed summary of `launchctl print gui/<uid>/town.vapor.vapord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchctlStatus {
    pub loaded: bool,
    pub state: Option<String>,
    pub pid: Option<u32>,
}

/// Parses key fields from `launchctl print gui/<uid>/town.vapor.vapord` output.
pub fn parse_launchctl_print_output(stdout: &str) -> LaunchctlStatus {
    let mut state = None;
    let mut pid = None;

    // Nested environment and resource-coalition dictionaries have their own state.
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let field_indent = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(indentation)
        .filter(|indent| *indent > 0)
        .min();
    for line in stdout
        .lines()
        .filter(|line| Some(indentation(line)) == field_indent)
    {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("state =") {
            let val = rest.trim();
            if !val.is_empty() {
                state = Some(val.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("pid =")
            && let Ok(parsed) = rest.trim().parse::<u32>()
        {
            pid = Some(parsed);
        }
    }

    LaunchctlStatus {
        loaded: true,
        state,
        pid,
    }
}

#[cfg(target_os = "macos")]
fn current_uid() -> Result<String, String> {
    let output = Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| format!("failed to run `id -u`: {e}"))?;
    if !output.status.success() {
        return Err(format!("`id -u` exited with {}", output.status));
    }
    let uid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if uid.is_empty() {
        return Err("`id -u` returned empty output".to_string());
    }
    Ok(uid)
}

#[cfg(target_os = "macos")]
pub fn launchctl_domain() -> Result<String, String> {
    Ok(format!("gui/{}", current_uid()?))
}

#[cfg(target_os = "macos")]
pub fn launchctl_service_target() -> Result<String, String> {
    Ok(format!("{}/{LAUNCH_AGENT_LABEL}", launchctl_domain()?))
}

#[cfg(target_os = "macos")]
pub fn run_launchctl(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("launchctl")
        .args(args)
        .output()
        .map_err(|e| format!("failed to invoke `launchctl {}`: {e}", args.join(" ")))
}

#[cfg(target_os = "macos")]
pub fn missing_launch_agent(output: &std::process::Output) -> bool {
    output.status.code() == Some(113)
        && String::from_utf8_lossy(&output.stderr)
            .contains(&format!("Could not find service \"{LAUNCH_AGENT_LABEL}\""))
}

pub fn systemctl(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("failed to run `systemctl --user {}`: {e}", args.join(" ")))
}

#[derive(Debug, PartialEq)]
pub enum ManagedService {
    Stopped,
    Running(u32),
}

pub fn managed_service() -> Result<ManagedService, String> {
    let unknown = "could not verify the state of the local vapord service";
    #[cfg(target_os = "macos")]
    {
        let target = launchctl_service_target()?;
        let output = run_launchctl(&["print", &target])?;
        if !output.status.success() {
            if missing_launch_agent(&output) {
                return Ok(ManagedService::Stopped);
            }
            return Err(unknown.into());
        }
        let info = String::from_utf8_lossy(&output.stdout);
        let service = parse_launchctl_print_output(&info);
        match (service.state.as_deref(), service.pid) {
            (Some("running"), Some(pid)) if pid > 0 => Ok(ManagedService::Running(pid)),
            (Some("not running" | "waiting"), None) => Ok(ManagedService::Stopped),
            _ => Err(unknown.into()),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let out = systemctl(&[
            "show",
            SYSTEMD_UNIT,
            "--property=LoadState,ActiveState,MainPID",
        ])?;
        if !out.status.success() {
            return Err(unknown.into());
        }
        let info = String::from_utf8_lossy(&out.stdout);
        let value = |key| info.lines().find_map(|line| line.strip_prefix(key));
        match (
            value("LoadState="),
            value("ActiveState="),
            value("MainPID=").and_then(|v| v.parse::<u32>().ok()),
        ) {
            (Some("loaded"), Some("active"), Some(pid)) if pid > 0 => {
                Ok(ManagedService::Running(pid))
            }
            (Some("loaded" | "not-found"), Some("inactive" | "failed"), Some(0)) => {
                Ok(ManagedService::Stopped)
            }
            _ => Err(unknown.into()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(unknown.into())
    }
}
