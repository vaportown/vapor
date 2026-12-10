// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The events Vapor's CLI and daemon may record, and the envelope they travel in (C2).
//! Every property is an enumerated value or a version string: never free text, paths,
//! prompts, terminal content, names of repositories, hosts, or branches, or emails.

use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};

/// The app recording events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Cli,
    Daemon,
}

impl App {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "vapor-cli",
            Self::Daemon => "vapord",
        }
    }
}

/// How a CLI command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitClass {
    Error,
    Ok,
    Panic,
    UserError,
}

impl ExitClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::UserError => "user_error",
            Self::Error => "error",
            Self::Panic => "panic",
        }
    }
}

/// The harness a session runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Claude,
    Codex,
    Agy,
}

impl Harness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
}

/// What an update check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    Blocked,
    Error,
    Current,
    Available,
}

impl UpdateCheckResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Available => "available",
            Self::Blocked => "blocked",
            Self::Error => "error",
        }
    }
}

/// How an update was applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateMethod {
    /// In the background, by the update mode `auto`.
    Auto,
    /// By `vapor update`.
    Manual,
    /// Back to a kept older version because the installed one was blocked.
    Rollback,
}

impl UpdateMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Rollback => "rollback",
        }
    }
}

/// One event from the C2 allowlist.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    InstallFirstRun,
    AppDailyActive,
    /// `command` is one of the CLI's enumerated subcommand names.
    CommandRun {
        command: &'static str,
        exit_class: ExitClass,
        duration: Duration,
    },
    UpdateChecked(UpdateCheckResult),
    UpdateApplied {
        from_version: String,
        to_version: String,
        method: UpdateMethod,
    },
    SessionStarted(Harness),
    RotationPerformed(Harness),
    AccountSignedIn,
    AccountSignedOut,
    /// Links the install id to the vapor.town user id the envelope carries.
    Identify {
        anon_distinct_id: String,
    },
    /// Built by [`crate::panic`]; its properties are already scrubbed.
    Exception(Map<String, Value>),
}

/// The C2 duration bucket.
pub fn duration_bucket(duration: Duration) -> &'static str {
    match duration.as_secs() {
        0 => "<1s",
        1..=9 => "1-10s",
        10..=59 => "10-60s",
        _ => ">60s",
    }
}

/// `text` when it looks like a version (`0.8.0`, `0.8.0-beta.1`), else `unknown`.
pub fn version_or_unknown(text: &str) -> String {
    let ok = !text.is_empty()
        && text.len() <= 32
        && text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    if ok {
        text.to_owned()
    } else {
        "unknown".to_owned()
    }
}

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Self::InstallFirstRun => "install_first_run",
            Self::AppDailyActive => "app_daily_active",
            Self::CommandRun { .. } => "command_run",
            Self::UpdateChecked(_) => "update_checked",
            Self::UpdateApplied { .. } => "update_applied",
            Self::SessionStarted(_) => "session_started",
            Self::RotationPerformed(_) => "rotation_performed",
            Self::AccountSignedIn => "account_signed_in",
            Self::AccountSignedOut => "account_signed_out",
            Self::Identify { .. } => "$identify",
            Self::Exception(_) => "$exception",
        }
    }

    fn properties(&self) -> Map<String, Value> {
        let value = match self {
            Self::InstallFirstRun
            | Self::AppDailyActive
            | Self::AccountSignedIn
            | Self::AccountSignedOut => json!({}),
            Self::CommandRun {
                command,
                exit_class,
                duration,
            } => json!({
                "command": command,
                "exit_class": exit_class.as_str(),
                "duration_bucket": duration_bucket(*duration),
            }),
            Self::UpdateChecked(result) => json!({"result": result.as_str()}),
            Self::UpdateApplied {
                from_version,
                to_version,
                method,
            } => json!({
                "from_version": version_or_unknown(from_version),
                "to_version": version_or_unknown(to_version),
                "method": method.as_str(),
            }),
            Self::SessionStarted(h) | Self::RotationPerformed(h) => {
                json!({"harness": h.as_str()})
            }
            Self::Identify { anon_distinct_id } => json!({"$anon_distinct_id": anon_distinct_id}),
            Self::Exception(props) => return props.clone(),
        };
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

/// The properties every event carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Context {
    pub arch: &'static str,
    pub channel: &'static str,
    pub install_method: &'static str,
    pub app: App,
    pub os: &'static str,
    pub build: &'static str,
    pub os_version: String,
    pub app_version: &'static str,
}

impl Context {
    /// This process's context.
    pub fn current(app: App) -> Self {
        let official = crate::build::official();
        let exe = std::env::current_exe().ok();
        Self {
            app,
            app_version: crate::build::VERSION,
            build: crate::build::build_id(),
            channel: crate::build::channel(official),
            os: crate::build::os(),
            os_version: crate::build::major_minor(
                vapor_os::host::os_version().as_deref().unwrap_or(""),
            ),
            arch: std::env::consts::ARCH,
            install_method: crate::build::install_method(exe.as_deref().map(Path::new), official),
        }
    }
}

/// The PostHog event `event` becomes: `distinct_id` is the install id, or the vapor.town
/// user id when `identified`.
pub fn envelope(
    context: &Context,
    event: &Event,
    distinct_id: &str,
    identified: bool,
    uuid: &str,
    timestamp: &str,
) -> Value {
    let mut properties = Map::new();
    properties.insert("app".into(), context.app.as_str().into());
    properties.insert("app_version".into(), context.app_version.into());
    properties.insert("build".into(), context.build.into());
    properties.insert("channel".into(), context.channel.into());
    properties.insert("os".into(), context.os.into());
    properties.insert("os_version".into(), context.os_version.clone().into());
    properties.insert("arch".into(), context.arch.into());
    properties.insert("install_method".into(), context.install_method.into());
    properties.insert("schema_v".into(), 1.into());
    properties.insert("$process_person_profile".into(), identified.into());
    properties.extend(event.properties());
    json!({
        "event": event.name(),
        "distinct_id": distinct_id,
        "uuid": uuid,
        "timestamp": timestamp,
        "properties": properties,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> Context {
        Context {
            app: App::Cli,
            app_version: "0.7.9",
            build: "abc",
            channel: "stable",
            os: "macos",
            os_version: "15.2".into(),
            arch: "aarch64",
            install_method: "script",
        }
    }

    #[test]
    fn command_runs_carry_only_enumerated_values() {
        let event = Event::CommandRun {
            command: "harness ls",
            exit_class: ExitClass::UserError,
            duration: Duration::from_millis(12_500),
        };
        let v = envelope(&context(), &event, "id", false, "u", "t");
        assert_eq!(v["event"], "command_run");
        let p = &v["properties"];
        assert_eq!(p["command"], "harness ls");
        assert_eq!(p["exit_class"], "user_error");
        assert_eq!(p["duration_bucket"], "10-60s");
        assert_eq!(p["app"], "vapor-cli");
        assert_eq!(p["schema_v"], 1);
        assert_eq!(p["$process_person_profile"], false);
        let keys: Vec<_> = p.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys.len(), 13, "{keys:?}");
    }

    #[test]
    fn duration_buckets_follow_the_contract() {
        assert_eq!(duration_bucket(Duration::from_millis(999)), "<1s");
        assert_eq!(duration_bucket(Duration::from_secs(1)), "1-10s");
        assert_eq!(duration_bucket(Duration::from_secs(10)), "10-60s");
        assert_eq!(duration_bucket(Duration::from_secs(60)), ">60s");
    }

    #[test]
    fn update_versions_that_are_not_versions_are_dropped() {
        let event = Event::UpdateApplied {
            from_version: "0.7.9".into(),
            to_version: "/Users/me/evil".into(),
            method: UpdateMethod::Manual,
        };
        let v = envelope(&context(), &event, "id", true, "u", "t");
        assert_eq!(v["properties"]["from_version"], "0.7.9");
        assert_eq!(v["properties"]["to_version"], "unknown");
        assert_eq!(v["properties"]["$process_person_profile"], true);
    }
}
