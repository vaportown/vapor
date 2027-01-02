// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Usage telemetry for the CLI, and `vapor telemetry status|enable|disable|reset`.
//!
//! The CLI queues events locally. Only vapord sends them.
//! A tracked command prints the pending notice after its own output
//! (before handing off to Trail, which takes over this process)
//! when stdin and stderr are terminals. Recording waits for that notice.
//! `vapor telemetry enable` can also print the notice. It marks the notice
//! as shown only when stderr is a terminal.

use std::io::IsTerminal;
use std::time::Instant;

use vapor_telemetry::package::DesktopUpdate;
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

fn show_notice(recorder: &telemetry::Recorder, person: bool, output: &mut impl std::io::Write) {
    recorder.refresh();
    if person
        && recorder.notice_pending()
        && writeln!(output, "\n{}", telemetry::notice_text()).is_ok()
    {
        let _ = recorder.mark_notice_shown();
    }
}

/// A successful exec never returns. Show the notice before handing off.
pub(crate) fn start_trail() -> Option<impl FnOnce(ResultCode)> {
    let recorder = telemetry::global()?;
    show_notice(
        recorder,
        interactive() && !crate::client::in_a_session(),
        &mut std::io::stderr(),
    );
    recorder.daily_active();
    Some(recorder.start_feature(Feature::TrailLaunch))
}

/// No exit code, client output, or error text travels with the result.
pub(crate) fn client_result(result: &Result<i32, String>) -> ResultCode {
    match result {
        Ok(0) => ResultCode::Ok,
        Ok(_) | Err(_) => ResultCode::Error,
    }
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
        show_notice(
            recorder,
            self.origin == Origin::Interactive,
            &mut std::io::stderr(),
        );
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
    ("refresh", "harness refresh"),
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
    ("proxy", "daemon proxy"),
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
        "local" => "local",
        "opencode" => "opencode",
        "history" => "history",
        "field" | "board" => "field",
        "work" => "work",
        "msg" | "message" => "msg",
        "pr" | "prs" => "prs",
        "guide" => "guide",
        "settings" => "settings",
        "completions" => "completions",
        // Reject retired commands without opening the telemetry state.
        "layout" | "view" => "passive",
        "approve-hook" | "grid" | "desktop" | "bug" => "passive",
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
        "grok" => "grok",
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

// The optional local build number can only confirm an update. It never sets
// an event field, even when the app supplies a malformed value.
fn desktop_observation(
    feature: DesktopFeature,
    extra: &[String],
) -> Result<Option<DesktopUpdate>, ()> {
    match (feature, extra) {
        (DesktopFeature::MacUpdateInstalling | DesktopFeature::MacServiceReady, [build]) => {
            let number = build.parse::<u64>().map_err(|_| ())?;
            if number == 0 || number.to_string() != *build {
                return Err(());
            }
            Ok(Some(if feature == DesktopFeature::MacServiceReady {
                DesktopUpdate::Ready(number)
            } else {
                DesktopUpdate::Installing(number)
            }))
        }
        (DesktopFeature::MacUpdateFailed, []) => Ok(Some(DesktopUpdate::Aborted)),
        (_, []) => Ok(None),
        _ => Err(()),
    }
}

// Only the bundled app uses this bridge. The app never supplies an install
// ID, event version, string property, destination, or consent file location.
fn mac(args: &[String]) -> Result<i32, String> {
    let invalid = || "Invalid Mac telemetry request.".to_string();
    let helper = std::env::current_exe().map_err(|_| invalid())?;
    if crate::client::in_a_session() || vapor_os::paths::app_helpers(&helper).is_none() {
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
        [op] if op == "abort-mac-update" => r.desktop_update(&helper, DesktopUpdate::Aborted),
        [op, label, extra @ ..] if op == "record-mac" => {
            let feature: DesktopFeature =
                serde_json::from_value(serde_json::Value::String(label.clone()))
                    .map_err(|_| invalid())?;
            if let Some(observation) = desktop_observation(feature, extra).map_err(|_| invalid())? {
                r.desktop_update(&helper, observation);
            }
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
    if matches!(
        sub,
        "notice-mac" | "acknowledge-mac" | "record-mac" | "abort-mac-update"
    ) {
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
                    if let Some(recorder) = telemetry::init(App::Cli)
                        && recorder.notice_pending()
                    {
                        recorder.mark_notice_shown().map_err(failed)?;
                    } else {
                        consent::mark_notice_shown(&paths.consent).map_err(failed)?;
                    }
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
    fn an_interactive_handoff_shows_one_notice_and_a_broken_output_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            consent: dir.path().join("telemetry.json"),
            state_dir: dir.path().join("state"),
        };
        let recorder = telemetry::Recorder::new(
            telemetry::Context {
                app: App::Cli,
                app_version: "1.0.0",
                build: "local",
                channel: "stable",
                os: "linux",
                os_version: "6.8".into(),
                arch: "aarch64",
                install_method: "script",
            },
            paths.clone(),
            vec![],
            false,
        );
        let mut output = vec![];
        show_notice(&recorder, false, &mut output);
        show_notice(&recorder, true, &mut &mut [0u8; 2][..]);
        assert!(output.is_empty());
        assert!(recorder.notice_pending());
        assert!(recorder.next_batch().is_none());
        show_notice(&recorder, true, &mut output);
        show_notice(&recorder, true, &mut output);
        assert_eq!(
            output,
            format!("\n{}\n", telemetry::notice_text()).as_bytes()
        );
        let body = recorder.next_batch().unwrap().body;
        let envelope: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let events = envelope["batch"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "install_first_run");
        assert_eq!(events[0]["properties"]["$process_person_profile"], false);
        assert_eq!(events[0]["properties"]["install_method"], "script");
        paths.change_consent(telemetry::Change::Disable).unwrap();
        show_notice(&recorder, true, &mut output);
        assert!(recorder.next_batch().is_none());
    }

    #[test]
    fn only_a_ready_or_installing_event_can_carry_a_local_build() {
        for feature in [
            DesktopFeature::MacServiceReady,
            DesktopFeature::MacUpdateInstalling,
        ] {
            for bad in [
                "",
                "0",
                "+3",
                "04",
                "1.2.3",
                "idle-relaunch",
                "private",
                "77\n",
                "999999999999999999999",
            ] {
                assert!(desktop_observation(feature, &[bad.into()]).is_err());
            }
            assert!(desktop_observation(feature, &["1".into(), "2".into()]).is_err());
        }
        assert!(matches!(
            desktop_observation(DesktopFeature::MacServiceReady, &["42".into()]),
            Ok(Some(DesktopUpdate::Ready(42)))
        ));
        assert!(matches!(
            desktop_observation(DesktopFeature::MacUpdateInstalling, &["42".into()]),
            Ok(Some(DesktopUpdate::Installing(42)))
        ));
        assert!(desktop_observation(DesktopFeature::MacLaunch, &["1".into()]).is_err());
    }

    #[test]
    fn client_results_report_only_the_exit_class() {
        assert_eq!(client_result(&Ok(0)), ResultCode::Ok);
        assert_eq!(client_result(&Ok(137)), ResultCode::Error);
        assert_eq!(client_result(&Err("private".into())), ResultCode::Error);
    }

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
        assert!(passive(name(&["layout", "preview"])));
        assert!(passive(name(&["view", "sample"])));
        assert_eq!(name(&["field", "find", "sensitive"]), "field");
        assert_eq!(name(&["opencode", "private"]), "opencode");
        assert_eq!(name(&["local", "pull", "private-model"]), "local");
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
