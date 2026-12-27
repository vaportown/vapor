// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Usage telemetry for the CLI, and `vapor telemetry status|enable|disable|reset`.
//!
//! The CLI queues events locally. Only vapord sends them.
//! A tracked command prints the pending notice after its own output
//! when stdin and stderr are terminals. Recording waits for that notice.
//! `vapor telemetry enable` can also print the notice. It marks the notice
//! as shown only when stderr is a terminal.

use std::io::IsTerminal;
use std::time::Instant;

use vapor_telemetry::{
    self as telemetry, App, DesktopFeature, Event, ExitClass, Feature, Loaded, Origin, Paths,
    ResultCode, State, consent,
};

/// How a command ended, for `command_run`.
pub(crate) enum Outcome {
    /// The arguments did not parse.
    Usage,
    /// The command returned this exit code.
    Exit(i32),
    /// The command returned an error.
    Failed,
}

/// One CLI run's telemetry.
pub(crate) struct Run {
    started: Instant,
    command: &'static str,
    origin: Origin,
}

// These commands run without opening the telemetry state.
const TRAIL_WAIT_REPORT: &str = "trail session-waits";
const CODEX_DOCTOR: &str = "doctor codex";

fn passive(command: &str) -> bool {
    matches!(
        command,
        "passive" | "telemetry" | "shepherd" | "version" | TRAIL_WAIT_REPORT | CODEX_DOCTOR
    )
}

/// Starts telemetry for a run of `vapor` with a fixed command label: sets up the recorder and the
/// panic hook, which restores the terminal before it records anything.
pub(crate) fn begin(command: &'static str) -> Run {
    let origin = if crate::client::in_a_session() {
        Origin::Agent
    } else if interactive() {
        Origin::Interactive
    } else {
        Origin::Automation
    };
    let run = Run {
        command,
        origin,
        started: Instant::now(),
    };
    if passive(command) {
        return run;
    }
    let Some(recorder) = telemetry::init(App::Cli) else {
        return run;
    };
    telemetry::install_panic_hook(crate::host_tty::restore_terminal);
    recorder.set_command(command, origin);
    run
}

fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

impl Run {
    /// The offline wait reader also skips the normal update notice.
    pub(crate) fn is_trail_wait_report(&self) -> bool {
        self.command == TRAIL_WAIT_REPORT
    }

    /// Records the run: the first-run notice when due, `command_run`, and
    /// `app_daily_active`. Writes local files only.
    pub(crate) fn finish(self, outcome: Outcome) {
        if passive(self.command) {
            return;
        }
        let Some(recorder) = telemetry::global() else {
            return;
        };
        // Another process may have changed the consent file during a long session.
        recorder.refresh();
        if recorder.notice_pending() && self.origin == Origin::Interactive {
            eprintln!("\n{}", telemetry::notice_text());
            let _ = recorder.mark_notice_shown();
        }
        let exit_class = match outcome {
            Outcome::Usage | Outcome::Exit(2) => ExitClass::UserError,
            Outcome::Exit(0) => ExitClass::Ok,
            Outcome::Exit(_) | Outcome::Failed => ExitClass::Error,
        };
        // Commands sessions run for themselves would swamp the counts of commands people
        // type, and a panic on the main thread already recorded this run.
        if !AGENT_COMMANDS.contains(&self.command) && !recorder.command_panicked() {
            recorder.record(Event::CommandRun {
                command: self.command,
                origin: self.origin,
                exit_class,
                duration: self.started.elapsed(),
            });
        }
        recorder.daily_active();
    }
}

/// Suppress high-volume background state polling.
const AGENT_COMMANDS: &[&str] = &["event", "notification", "presence", "attention"];

const HARNESS: &[(&str, &str)] = &[
    ("ls", "harness ls"),
    ("list", "harness ls"),
    ("add", "harness add"),
    ("import", "harness import"),
    ("status", "harness status"),
    ("hold", "harness hold"),
    ("unhold", "harness unhold"),
    ("rm", "harness rm"),
    ("remove", "harness rm"),
    ("claim-reset", "harness claim-reset"),
    ("switch", "harness switch"),
    ("login", "harness login"),
    ("health", "harness health"),
    ("resets", "harness resets"),
    ("renew", "harness renew"),
];
const DAEMON: &[(&str, &str)] = &[
    ("install", "daemon install"),
    ("start", "daemon start"),
    ("restart", "daemon restart"),
    ("stop", "daemon stop"),
    ("uninstall", "daemon uninstall"),
    ("status", "daemon status"),
];
const SESSIONS: &[(&str, &str)] = &[
    ("resume", "sessions resume"),
    ("approve", "sessions approve"),
    ("input", "sessions input"),
];

fn sub(second: Option<&str>, table: &[(&str, &'static str)], group: &'static str) -> &'static str {
    second
        .and_then(|s| table.iter().find(|(word, _)| *word == s))
        .map_or(group, |(_, name)| name)
}

/// The enumerated name of the subcommand `args` runs: never an argument's value.
pub(crate) fn command_name(args: &[String]) -> &'static str {
    let Some(first) = args.first() else {
        return "tui";
    };
    let second = args.get(1).map(String::as_str);
    match crate::compat::aliases::command(first) {
        "-h" | "--help" | "help" => "help",
        "-V" | "--version" | "version" => "version",
        "tui" | "--here" => "tui",
        "agent" => "agent",
        "opencode" => "opencode",
        "history" => "history",
        "field" | "board" => "field",
        "work" => "work",
        "view" => "view",
        "msg" | "message" => "msg",
        "pr" | "prs" => "prs",
        "guide" => "guide",
        "settings" => "settings",
        "completions" => "completions",
        "approve-hook" | "grid" | "desktop" | "layout" | "bug" => "passive",
        "trail" if crate::trail::is_wait_report(&args[1..]) => TRAIL_WAIT_REPORT,
        "trail" => "trail",
        "event" | "events" => "event",
        "notification" | "notifications" => "notification",
        "shepherd" => "shepherd",
        "presence" => "presence",
        "attention" => "attention",
        "ask" => "ask",
        "land" => "land",
        "monitor" | "monitors" => "monitor",
        "mission" | "missions" => "mission",
        "claude" => "claude",
        "codex" => "codex",
        "agy" | "antigravity" => "agy",
        "harness" | "harnesses" => sub(second, HARNESS, "harness"),
        "daemon" => sub(second, DAEMON, "daemon"),
        "rex" => "rex",
        "dispatch" => "dispatch",
        "sessions" | "session" => sub(second, SESSIONS, "sessions"),
        "search" => "search",
        "doctor" if second == Some("codex") => CODEX_DOCTOR,
        "doctor" => "doctor",
        "update" | "self-update" => "update",
        "telemetry" => "telemetry",
        _ => "unknown",
    }
}

// Only the bundled app uses this bridge. The app never supplies an install
// ID, version, string property, destination, or consent file location.
fn mac(args: &[String]) -> Result<i32, String> {
    let invalid = || "Invalid Mac telemetry request.".to_string();
    if crate::client::in_a_session()
        || !std::env::current_exe().is_ok_and(|p| vapor_os::paths::app_helpers(&p).is_some())
    {
        return Err(invalid());
    }
    let Some(r) = telemetry::init(App::Desktop) else {
        return Ok(1);
    };
    match args {
        [op] if op == "notice-mac" => match r.state() {
            State::AwaitingNotice => println!("VAPOR_MAC_NOTICE_1\n{}", telemetry::notice_text()),
            State::On => (),
            State::Off(_) => return Ok(1),
        },
        [op] if op == "acknowledge-mac" => {
            r.mark_notice_shown().map_err(|_| invalid())?;
            if r.state() != State::On {
                return Ok(1);
            }
        }
        [op, label] if op == "record-mac" => {
            let feature: DesktopFeature =
                serde_json::from_value(serde_json::Value::String(label.clone()))
                    .map_err(|_| invalid())?;
            let result = match feature {
                DesktopFeature::MacRexFailed
                | DesktopFeature::MacRexOpenFailed
                | DesktopFeature::MacTerminalFailed
                | DesktopFeature::MacUpdateFailed => ResultCode::Error,
                DesktopFeature::MacServiceReady | DesktopFeature::MacRexReady => ResultCode::Ready,
                _ => ResultCode::Ok,
            };
            r.record(Event::FeatureUsed(Feature::Desktop(feature), result, None));
            r.daily_active();
        }
        _ => return Err(invalid()),
    }
    Ok(0)
}

const USAGE: &str = "usage: vapor telemetry [status|enable|disable|reset [--force]]";

fn disabled_text(consent: &std::path::Path) -> String {
    format!(
        "Telemetry is off in {consent:?}.\n\
A running `vapord` applies the change when it next reads the same file."
    )
}

/// `vapor telemetry status|enable|disable|reset`.
pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    let paths = Paths::current().ok_or("HOME must name an absolute folder")?;
    let sub = args.first().map(String::as_str).unwrap_or("status");
    if matches!(sub, "notice-mac" | "acknowledge-mac" | "record-mac") {
        return mac(args);
    }
    let force = match args.get(1).map(String::as_str) {
        None => false,
        Some("--force") if sub == "reset" && args.len() == 2 => true,
        Some(_) => return Err(USAGE.to_string()),
    };
    let failed = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            e.to_string()
        } else {
            format!("could not write `{}`: {e}", paths.consent.display())
        }
    };
    match sub {
        "status" => {
            print!("{}", status_text(&paths));
            Ok(0)
        }
        "enable" => {
            let consent = paths
                .change_consent(telemetry::Change::Enable)
                .map_err(failed)?;
            if consent.notice_shown_at.is_none() {
                eprintln!("{}", telemetry::notice_text());
                // Marked only when a person could read it.
                if std::io::stderr().is_terminal() {
                    consent::mark_notice_shown(&paths.consent).map_err(failed)?;
                }
            }
            println!("Telemetry is on, with a new install id.");
            print_overrides();
            Ok(0)
        }
        "disable" => {
            paths
                .change_consent(telemetry::Change::Disable)
                .map_err(failed)?;
            println!("{}", disabled_text(&paths.consent));
            Ok(0)
        }
        "reset" => {
            let consent = paths
                .change_consent(telemetry::Change::Reset { force })
                .map_err(failed)?;
            println!("New install id: {}", consent.install_id);
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(0)
        }
        other => Err(format!("unknown `telemetry` subcommand `{other}`\n{USAGE}")),
    }
}

fn print_overrides() {
    let overrides = telemetry::process_overrides(true);
    if let Some(first) = overrides.first() {
        println!("It stays off in this environment: {}.", first.describe());
    }
}

fn status_text(paths: &Paths) -> String {
    let overrides = telemetry::process_overrides(true);
    let loaded = consent::load(&paths.consent);
    let remote = telemetry::state::LocalState::load_remote(&paths.state_dir);
    let state = telemetry::policy::decide(
        &overrides,
        &loaded,
        telemetry::state::remote_enabled(remote.as_ref(), telemetry::time::now_secs()),
    );
    let mut out = String::new();
    let summary = match state {
        State::On => "on".to_string(),
        State::AwaitingNotice => "on, sending nothing until the first-run notice is shown".into(),
        State::Off(off) => format!("off ({})", off.describe()),
    };
    out.push_str(&format!("Telemetry: {summary}\n"));
    let file = match &loaded {
        Loaded::Missing => "not created yet".to_string(),
        Loaded::Unreadable => "unreadable".to_string(),
        Loaded::Found(c) if c.enabled => "enabled".to_string(),
        Loaded::Found(_) => "disabled".to_string(),
    };
    out.push_str(&format!(
        "Consent file: {} ({file})\n",
        paths.consent.display()
    ));
    if let Loaded::Found(c) = &loaded {
        out.push_str(&format!(
            "Notice shown: {}\n",
            c.notice_shown_at.as_deref().unwrap_or("not yet")
        ));
        out.push_str(&format!("Install id: {}\n", c.install_id));
    }
    for o in &overrides {
        out.push_str(&format!("Override: {}\n", o.describe()));
    }
    out.push_str(&format!(
        "Sends to: {}/t/batch, from vapord\nDetails: {}\n",
        telemetry::base_url(),
        telemetry::PRIVACY_URL
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_scope_names_the_consent_file_in_the_disable_message() {
        let path = std::path::Path::new("/custom/vapor/telemetry.json");
        let text = disabled_text(path);
        assert!(text.contains("/custom/vapor/telemetry.json"));
        assert!(text.contains("vapord"));
        assert!(!text.contains("every Vapor app"));
    }

    fn name(args: &[&str]) -> &'static str {
        command_name(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn command_names_are_enumerated_and_never_carry_argument_values() {
        assert!(passive(name(&["doctor", "codex", "--invalid"])));
        assert!(passive(name(&["shepherd", "check", "--invalid"])));
        assert_eq!(name(&["field", "find", "sensitive"]), "field");
        assert_eq!(name(&["opencode", "private"]), "opencode");
        assert_eq!(name(&["harness", "login", "private"]), "harness login");
        assert_eq!(name(&["doctor", "--json"]), "doctor");
        assert_eq!(name(&[]), "tui");
        assert_eq!(name(&["harness", "ls"]), "harness ls");
        assert_eq!(name(&["harness", "rm", "claude:work"]), "harness rm");
        assert_eq!(name(&["harness", "secret-name"]), "harness");
        assert_eq!(name(&["daemon", "restart"]), "daemon restart");
        assert_eq!(name(&["search", "my private query"]), "search");
        assert_eq!(name(&["presence", "wait", "--until", "idle"]), "presence");
        assert_eq!(
            name(&["trail", "--d", "ledger", "session-waits"]),
            TRAIL_WAIT_REPORT
        );
        assert_eq!(
            name(&["trail", "--db", "session-waits", "approvals"]),
            "trail"
        );
        assert_eq!(name(&["claude", "--resume", "abc"]), "claude");
        assert_eq!(name(&["/Users/me/some/path"]), "unknown");
        assert_eq!(name(&["--version"]), "version");
        assert!(passive(name(&["--version"])));
        assert!(passive(name(&["-V"])));
        assert!(passive(name(&["version"])));
    }
}
