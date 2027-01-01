// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
    Desktop,
}

impl App {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "vapor-cli",
            Self::Daemon => "vapord",
            Self::Desktop => "vapor-desktop",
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
    Grok,
}

impl Harness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Grok => "grok",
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMethod {
    /// In the background, by the update mode `auto`.
    Auto,
    /// By `vapor update`.
    Manual,
    /// Back to a kept older version, manually or following a withdrawal.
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

/// Keep external packages out of the self-updater lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliedBy {
    Updater(UpdateMethod),
    Brew,
    Sparkle,
}

impl AppliedBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Updater(method) => method.as_str(),
            Self::Brew => "brew",
            Self::Sparkle => "sparkle",
        }
    }
}

/// A fixed vocabulary prevents a screen action or helper argument carrying user text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    ServiceReady,
    MissionCompleted,
    TrailLaunch,
    OpencodeLaunch,
    SessionEnd,
    Rotation,
    HomeLaunch,
    HomeAnswer,
    HomeMission,
    HomeSettings,
    HomeLogin,
    HomeSwitch,
    HomeOpen,
    #[serde(untagged)]
    Desktop(DesktopFeature),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopFeature {
    MacLaunch,
    MacSetupShown,
    MacRexInstallStarted,
    MacRexInstalled,
    MacRexReady,
    MacRexFailed,
    MacSetupSkipped,
    MacServiceReady,
    MacRexOpened,
    MacRexOpenFailed,
    MacTerminalStarted,
    MacTerminalFailed,
    MacUpdateAvailable,
    MacUpdateDownloaded,
    MacUpdateInstalling,
    MacUpdateFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultCode {
    Started,
    Ok,
    Error,
    Blocked,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Agent,
    Interactive,
    Automation,
}

/// One event from the C2 allowlist.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    InstallFirstRun,
    AppDailyActive,
    /// `command` is one of the CLI's enumerated subcommand names.
    CommandRun {
        command: &'static str,
        origin: Origin,
        exit_class: ExitClass,
        duration: Duration,
    },
    FeatureUsed(Feature, ResultCode, Option<Harness>),
    UpdateLifecycle(crate::update::Lifecycle),
    UpdateChecked(UpdateCheckResult),
    UpdateApplied {
        from_version: String,
        to_version: String,
        method: AppliedBy,
    },
    SessionStarted(Harness),
    RotationPerformed(Harness),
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
    let digits = |s: &str| {
        !s.is_empty()
            && s.len() <= 9
            && (s == "0" || !s.starts_with('0'))
            && s.bytes().all(|b| b.is_ascii_digit())
    };
    let (base, suffix) = text
        .split_once('-')
        .map_or((text, None), |(v, s)| (v, Some(s)));
    let ok = text.len() <= 32
        && base.split('.').count() == 3
        && base.split('.').all(digits)
        && suffix.is_none_or(|s| {
            let (channel, index) = s.split_once('.').map_or((s, None), |(c, i)| (c, Some(i)));
            matches!(channel, "alpha" | "beta" | "rc") && index.is_none_or(digits)
        });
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
            Self::FeatureUsed(..) => "feature_used",
            Self::UpdateLifecycle(_) => "update_lifecycle",
            Self::UpdateChecked(_) => "update_checked",
            Self::UpdateApplied { .. } => "update_applied",
            Self::SessionStarted(_) => "session_started",
            Self::RotationPerformed(_) => "rotation_performed",
            Self::Exception(_) => "$exception",
        }
    }

    fn properties(&self) -> Map<String, Value> {
        let value = match self {
            Self::InstallFirstRun | Self::AppDailyActive => json!({}),
            Self::CommandRun {
                command,
                origin,
                exit_class,
                duration,
            } => json!({
                "command": command,
                "origin": origin,
                "exit_class": exit_class.as_str(),
                "duration_bucket": duration_bucket(*duration),
            }),
            Self::FeatureUsed(feature, result, harness) => {
                let mut props = json!({"feature": feature, "result": result});
                if let Some(h) = harness {
                    props["harness"] = h.as_str().into();
                }
                props
            }
            Self::UpdateLifecycle(observation) => return observation.properties(),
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

/// The PostHog event `event` becomes. `distinct_id` is the install id.
pub fn envelope(
    context: &Context,
    event: &Event,
    distinct_id: &str,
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
    properties.insert("$process_person_profile".into(), false.into());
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
            origin: Origin::Agent,
            exit_class: ExitClass::UserError,
            duration: Duration::from_millis(12_500),
        };
        let v = envelope(&context(), &event, "id", "u", "t");
        assert_eq!(v["event"], "command_run");
        let p = &v["properties"];
        assert_eq!(p["command"], "harness ls");
        assert_eq!(p["exit_class"], "user_error");
        assert_eq!(p["duration_bucket"], "10-60s");
        assert_eq!(p["app"], "vapor-cli");
        assert_eq!(p["schema_v"], 1);
        assert_eq!(p["$process_person_profile"], false);
        let keys: Vec<_> = p.as_object().unwrap().keys().cloned().collect();
        assert_eq!(p["origin"], "agent");
        assert_eq!(keys.len(), 14, "{keys:?}");
    }

    #[test]
    fn screen_and_desktop_events_accept_only_enum_values() {
        for word in ["mac_update_failed", "mac_rex_installed", "mac_launch"] {
            let value: DesktopFeature = serde_json::from_value(json!(word)).unwrap();
            assert_eq!(
                Event::FeatureUsed(Feature::Desktop(value), ResultCode::Ok, None).properties(),
                json!({"feature":word,"result":"ok"})
                    .as_object()
                    .unwrap()
                    .clone()
            );
        }
        for word in [
            "mac_launch_private",
            "private",
            "session_end",
            "mac_update_failed\n",
        ] {
            assert!(serde_json::from_value::<DesktopFeature>(json!(word)).is_err());
        }
        let end = Event::FeatureUsed(Feature::SessionEnd, ResultCode::Error, Some(Harness::Agy));
        assert_eq!(
            end.properties(),
            json!({"feature":"session_end","result":"error","harness":"agy"})
                .as_object()
                .unwrap()
                .clone()
        );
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
        for raw in [
            "1private",
            "1.2.3-account",
            "1.2.3+host",
            "1..2",
            "1.2.3-beta.ticket",
        ] {
            assert_eq!(version_or_unknown(raw), "unknown");
        }
        for raw in ["0.8.16", "1.2.3-beta.1"] {
            assert_eq!(version_or_unknown(raw), raw);
        }
        let event = Event::UpdateApplied {
            from_version: "0.7.9".into(),
            to_version: "/Users/me/evil".into(),
            method: AppliedBy::Updater(UpdateMethod::Manual),
        };
        let v = envelope(&context(), &event, "id", "u", "t");
        assert_eq!(v["properties"]["from_version"], "0.7.9");
        assert_eq!(v["properties"]["to_version"], "unknown");
    }
}
