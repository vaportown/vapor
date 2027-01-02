// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::client::{VaporClient, only_the_person, spawn_session_task};
use crate::daemon::{
    DEFAULT_LISTEN_ADDR, InstallOptions, install_daemon, restart_daemon, start_daemon,
    status_daemon, stop_daemon, uninstall_daemon,
};
use crate::doctor::{collect_doctor_report, format_doctor_report};
use crate::rex::{RexEnv, rex_status_summary};
use crate::swap::{PtySessionRunner, RunnerConfig, handover::Opening};
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
use std::time::{Duration, Instant};
use vapor_proto::home::{Client, Role};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AdoptSessionRequest, AttachTaskRequest,
    ClaimResetStatus, DispatchRequest, HostId, ProviderKind, TaskRecord,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

mod agent;
mod connection_session;
mod connections;
mod harness_login;
mod harness_refresh;
mod local;
mod opencode;
pub use opencode::{SummaryRoute, opencode_data};
pub(crate) use opencode::{
    fallback as paid_fallback, launch as openrouter_launch, openrouter_models,
};
mod settings;
mod shepherd;
mod subscription;
mod to_daemon;
mod usage;
use crate::shared::{account_room, label, session_row, session_table_header, terminal_safe};
use to_daemon::{Registration, ToDaemon};
pub(crate) use usage::asks_for_help;
use vapor_providers::session_options::Saved;

mod desktop;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Agent(ProviderKind),
    AgentSetup,
    Local(local::Action),
    OpenCode(opencode::Action),
    Connections(Vec<String>),
    ConnectionWrapper(String),
    MissionWrapper(ProviderKind, String),
    Grid(Vec<String>),
    Trail(Vec<String>),
    History(Vec<String>),
    SessionApproval(Vec<String>),
    SessionInput(Vec<String>),
    Event(Vec<String>),
    Notification(Vec<String>),
    Shepherd(shepherd::Action),
    Presence(Vec<String>),
    Attention(Vec<String>),
    Ask(Vec<String>),
    Land(Vec<String>),
    Monitor(Vec<String>),
    Msg(Vec<String>),
    Prs(Vec<String>),
    ApproveHook(Vec<String>),
    /// `vapor guide`: the reference for an agent working in a Vapor session.
    Guide,
    Desktop(Vec<String>),
    Bug {
        json: bool,
    },
    Settings(Vec<String>),
    Mission(Vec<String>),
    Guidance(Vec<String>),
    Field(Vec<String>),
    Work(crate::work::Plan),
    Search {
        query: String,
        project: Option<String>,
    },
    Help,
    Version,
    /// The one screen. `here` keeps it in this terminal, also in Rex.
    Home {
        here: bool,
    },
    NativeResumeWrapper {
        task_id: String,
    },
    RunProvider {
        provider: ProviderKind,
        extra_args: Vec<String>,
    },
    /// What a client says about itself, such as its help or its version.
    AskClient {
        provider: ProviderKind,
        extra_args: Vec<String>,
    },
    PoolLs,
    PoolAdd {
        id: Option<String>,
        provider: ProviderKind,
        label: Option<String>,
        config_dir: Option<String>,
        host: Option<String>,
        email: Option<String>,
        browser_profile: Option<String>,
    },
    PoolImport,
    PoolStatus,
    PoolRefresh {
        provider: ProviderKind,
        json: bool,
    },
    PoolHealth {
        json: bool,
        provider: Option<ProviderKind>,
    },
    PoolResets {
        harness: Option<String>,
        since_days: u64,
        json: bool,
    },
    PoolSwitch {
        account_id: String,
    },
    PoolUnhold {
        account_id: String,
    },
    PoolRm {
        account_id: String,
        force: bool,
    },
    PoolClaimReset {
        account_id: String,
    },
    HarnessLogin(harness_login::Who),
    PoolRenew {
        account_id: String,
    },
    DaemonProxy(vapor_providers::proxy::Action),
    DaemonInstall(InstallOptions),
    DaemonStart,
    DaemonRestart {
        force: bool,
    },
    DaemonStop,
    DaemonUninstall,
    DaemonStatus,
    RexStatus,
    RexOpen,
    RexKey,
    RexRecovery(Option<bool>),
    RexRestore(String),
    /// In a tab that the daemon opened for what the person typed in another terminal.
    RexTyped(PathBuf),
    RoutedDispatch {
        request: vapor_proto::dispatch::RoutedDispatchRequest,
        person_prompt: bool,
        prompt_stdin: bool,
        json: bool,
    },
    Dispatch {
        project: Option<String>,
        cwd: Option<String>,
        provider: Option<ProviderKind>,
        host_id: Option<HostId>,
        prompt: String,
    },
    Tasks,
    /// Reopen named sessions. Without IDs, list lost Claude sessions or reopen them all.
    SessionResume {
        ids: Vec<String>,
        all: bool,
    },
    Doctor {
        json: bool,
    },
    CodexDoctor {
        json: bool,
    },
    Telemetry(Vec<String>),
    Completions(crate::completions::Action),
    Update(Vec<String>),
}

// Every new parsed command must choose a fixed label or deliberately opt out.
// spec[impl telemetry.event.never-content] spec[impl telemetry.event.enumerated]
impl Command {
    fn label(&self) -> &'static str {
        match self {
            Self::Agent(_) => "agent",
            Self::AgentSetup => "agent setup",
            Self::Local(_) => "local",
            Self::OpenCode(_) => "opencode",
            Self::Connections(_)
            | Self::ConnectionWrapper(_)
            | Self::Guidance(_)
            | Self::Grid(_)
            | Self::Desktop(_)
            | Self::Bug { .. }
            | Self::AskClient { .. }
            | Self::ApproveHook(_)
            | Self::RexTyped(_) => "passive",
            Self::Trail(a) if crate::trail::is_wait_report(a) => "trail session-waits",
            Self::Trail(_) => "trail",
            Self::History(_) => "history",
            Self::SessionApproval(_) => "sessions approve",
            Self::SessionInput(_) => "sessions input",
            Self::Event(_) => "event",
            Self::Notification(_) => "notification",
            Self::Shepherd(_) => "shepherd",
            Self::Presence(_) => "presence",
            Self::Attention(_) => "attention",
            Self::Ask(_) => "ask",
            Self::Land(_) => "land",
            Self::Monitor(_) => "monitor",
            Self::Msg(_) => "msg",
            Self::Prs(_) => "prs",
            Self::Guide => "guide",
            Self::Settings(_) => "settings",
            Self::Mission(_) => "mission",
            Self::Field(args) if args.first().is_some_and(|a| a == "find") => "field find",
            Self::Field(_) => "field",
            Self::Work(_) => "work",
            Self::Search { .. } => "search",
            Self::Help => "help",
            Self::Version => "version",
            Self::Home { .. } => "tui",
            Self::NativeResumeWrapper { .. } | Self::SessionResume { .. } => "sessions resume",
            Self::RunProvider { provider, .. } | Self::MissionWrapper(provider, _) => {
                provider.command()
            }
            Self::PoolLs => "harness ls",
            Self::PoolAdd { .. } => "harness add",
            Self::PoolImport => "harness import",
            Self::PoolStatus => "harness status",
            Self::PoolRefresh { .. } => "harness refresh",
            Self::PoolHealth { .. } => "harness health",
            Self::PoolResets { .. } => "harness resets",
            Self::PoolSwitch { .. } => "harness switch",
            Self::PoolUnhold { .. } => "harness unhold",
            Self::PoolRm { .. } => "harness rm",
            Self::PoolClaimReset { .. } => "harness claim-reset",
            Self::HarnessLogin(_) => "harness login",
            Self::PoolRenew { .. } => "harness renew",
            Self::DaemonProxy(_) => "daemon proxy",
            Self::DaemonInstall(_) => "daemon install",
            Self::DaemonStart => "daemon start",
            Self::DaemonRestart { .. } => "daemon restart",
            Self::DaemonStop => "daemon stop",
            Self::DaemonUninstall => "daemon uninstall",
            Self::DaemonStatus => "daemon status",
            Self::RexStatus
            | Self::RexOpen
            | Self::RexKey
            | Self::RexRecovery(_)
            | Self::RexRestore(_) => "rex",
            Self::Dispatch { .. } | Self::RoutedDispatch { .. } => "dispatch",
            Self::Tasks => "sessions",
            Self::Doctor { .. } => "doctor",
            Self::CodexDoctor { .. } => "doctor codex",
            Self::Telemetry(_) => "telemetry",
            Self::Completions(_) => "completions",
            Self::Update(_) => "update",
        }
    }
}

/// Running sessions and old prompts, also in other projects, still call these names. The sentence
/// is what an agent acts on, so it says what to do instead. They go after one release.
const FILES_GONE: &str = "Save the report in a Markdown file in the project.";

fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(Command::Home { here: false });
    };

    let command = crate::compat::aliases::command(first.as_str());
    let mut iter = usage::or_help(command, iter.collect()).into_iter();
    if let Some((_, provider)) = vapor_proto::missions::SPARE_WRAPPERS
        .into_iter()
        .find(|(word, _)| command == *word)
    {
        return match (iter.next().as_deref(), iter.next(), iter.next()) {
            (Some("--task"), Some(id), None) if !id.is_empty() => {
                Ok(Command::MissionWrapper(provider, id))
            }
            _ => Err("Start extra work from a mission.".into()),
        };
    }
    match command {
        "-h" | "--help" | "help" => Ok(Command::Help),
        // The other commands know the word themselves.
        "-V"
        | "--version"
        | "version"
        | "--here"
        | "home"
        | "search"
        | "agent"
        | "approve-hook"
        | "native-resume-wrapper"
            if iter.as_slice() == ["--help"] =>
        {
            Ok(Command::Help)
        }
        "-V" | "--version" | "version" => alone(iter, Command::Version, "version"),
        "tui" => parse_tui_args(iter),
        "--here" | "home" => match iter.next() {
            None => Ok(Command::Home { here: true }),
            Some(_) => Err("Usage: vapor --here".into()),
        },
        "agent" => match (iter.next().as_deref(), iter.next().as_deref(), iter.next()) {
            (Some("setup"), None, None) => Ok(Command::AgentSetup),
            (Some(name @ ("claude" | "codex" | "agy")), Some("--stdio"), None) => {
                Ok(Command::Agent(parse_provider(name)?))
            }
            _ => Err("usage: vapor agent setup | vapor agent <claude|codex|agy> --stdio".into()),
        },
        "connections" => Ok(Command::Connections(iter.collect())),
        "connection-wrapper" => {
            let mut args = iter.collect();
            let id = extract_task_flag(&mut args)?;
            match id {
                Some(id) if args.is_empty() => Ok(Command::ConnectionWrapper(id)),
                _ => Err("Choose the connection from the Vapor screen.".into()),
            }
        }
        "local" => local::parse(iter.collect()).map(Command::Local),
        "opencode" => opencode::parse(iter.collect()).map(Command::OpenCode),
        "history" => Ok(Command::History(iter.collect())),
        "grid" => Ok(Command::Grid(iter.collect())),
        "trail" => Ok(Command::Trail(iter.collect())),
        "event" | "events" => Ok(Command::Event(iter.collect())),
        "notification" | "notifications" => Ok(Command::Notification(iter.collect())),
        "shepherd" => shepherd::parse(iter).map(Command::Shepherd),
        "presence" => Ok(Command::Presence(iter.collect())),
        "attention" => Ok(Command::Attention(iter.collect())),
        "ask" => {
            let args: Vec<String> = iter.collect();
            if args
                .iter()
                .take_while(|a| *a != "--")
                .any(|a| a == "--forum")
            {
                return Err(vapor_notify::REPORT_GONE.into());
            }
            Ok(Command::Ask(args))
        }
        "report" => Err(vapor_notify::REPORT_GONE.into()),
        "bug" => match (iter.next().as_deref(), iter.next()) {
            (None, None) => Ok(Command::Bug { json: false }),
            (Some("--json"), None) => Ok(Command::Bug { json: true }),
            (Some("--help"), None) => Ok(Command::Help),
            _ => Err("usage: vapor bug [--json]".into()),
        },
        "land" => Ok(Command::Land(iter.collect())),
        "monitor" | "monitors" => Ok(Command::Monitor(iter.collect())),
        "msg" | "message" => Ok(Command::Msg(iter.collect())),
        "prs" | "pr" => Ok(Command::Prs(iter.collect())),
        "approve-hook" => Ok(Command::ApproveHook(iter.collect())),
        "forum" => Err(vapor_notify::REPORT_GONE.into()),
        "guidance" => Ok(Command::Guidance(iter.collect())),
        "field" | "board" => Ok(Command::Field(iter.collect())),
        "work" => crate::work::parse(iter.as_slice()).map(Command::Work),
        "files" => Err(FILES_GONE.into()),
        "login" | "logout" => Err("Run `vapor harness login` to sign a login in.".into()),
        "guide" => match iter.next().as_deref() {
            None => Ok(Command::Guide),
            Some("-h" | "--help") => Ok(Command::Help),
            Some(flag) => Err(format!("unexpected argument `{flag}` for `vapor guide`")),
        },
        "desktop" => Ok(Command::Desktop(iter.collect())),
        "settings" => Ok(Command::Settings(iter.collect())),
        "mission" | "missions" => Ok(Command::Mission(iter.collect())),
        "native-resume-wrapper" => match (iter.next(), iter.next()) {
            (Some(task_id), None) if !task_id.is_empty() => {
                Ok(Command::NativeResumeWrapper { task_id })
            }
            _ => Err("A native resume wrapper requires its task ID.".into()),
        },
        "model-wrapper" => Err("This pane cannot start a session. You can close it.".into()),
        name if ProviderKind::from_command(name).is_some() => {
            Ok(client(parse_provider(name)?, iter.collect()))
        }
        "harness" | "harnesses" => parse_pool_args(iter),
        "daemon" => parse_daemon_args(iter),
        "rex" => parse_rex_args(iter),
        "dispatch" => parse_dispatch_args(iter),
        "sessions" | "session" => match iter.next().as_deref() {
            None => Ok(Command::Tasks),
            Some("approve") => Ok(Command::SessionApproval(iter.collect())),
            Some("input") => {
                let args: Vec<String> = iter.collect();
                if let Some(word @ ("view" | "paired")) = args.first().map(String::as_str) {
                    return Err(format!(
                        "unexpected argument `{word}` for `vapor sessions input`"
                    ));
                }
                Ok(Command::SessionInput(args))
            }
            Some("-h" | "--help") => Ok(Command::Help),
            Some("resume") => parse_session_resume_args(iter),
            Some(flag) => Err(format!("unexpected argument `{flag}` for `vapor sessions`")),
        },
        "search" => {
            let usage = "usage: vapor search <query> [--project <name>]";
            let query = iter
                .next()
                .filter(|q| !q.trim().is_empty() && !q.starts_with("--"))
                .ok_or(usage)?;
            let project = match iter.next().as_deref() {
                None => None,
                Some("--project") => Some(iter.next().ok_or("missing project name")?),
                Some(_) => return Err(usage.into()),
            };
            if iter.next().is_some() {
                return Err(usage.into());
            }
            Ok(Command::Search { query, project })
        }
        "doctor" => parse_doctor_args(iter),
        "update" | "self-update" => Ok(Command::Update(iter.collect())),
        "telemetry" => Ok(Command::Telemetry(iter.collect())),
        "completions" => crate::completions::parse_args(iter).map(Command::Completions),
        other => Err(format!(
            "unknown subcommand `{other}` (run `vapor --help` for usage)"
        )),
    }
}

fn client(provider: ProviderKind, extra_args: Vec<String>) -> Command {
    let named = connection_session::named(&extra_args)
        || extra_args
            .iter()
            .take_while(|a| *a != "--")
            .any(|a| a == "--subscription");
    if named && asks_for_help(&extra_args) {
        Command::Connections(vec!["--help".to_owned()])
    } else if !named && crate::rex::typed::asks_the_client(&extra_args) {
        Command::AskClient {
            provider,
            extra_args,
        }
    } else {
        Command::RunProvider {
            provider,
            extra_args,
        }
    }
}

/// A command that takes no more words.
fn alone(
    mut words: impl Iterator<Item = String>,
    parsed: Command,
    command: &str,
) -> Result<Command, String> {
    match words.next() {
        None => Ok(parsed),
        Some(word) => Err(format!(
            "unexpected argument `{word}` for `vapor {command}`"
        )),
    }
}

/// The harness ID after `vapor harness` and one of its parts.
fn harness_id(words: &mut impl Iterator<Item = String>, part: &str) -> Result<String, String> {
    match words.next().filter(|word| !word.is_empty()) {
        None => Err(format!("missing `<harness-id>` for `vapor harness {part}`")),
        Some(flag) if flag.starts_with('-') => {
            Err(format!("unknown flag `{flag}` for `vapor harness {part}`"))
        }
        Some(id) => Ok(id),
    }
}

/// The name of the old screen opens the new one, and its flags change nothing.
fn parse_tui_args(mut flags: impl Iterator<Item = String>) -> Result<Command, String> {
    let old = ["--graphics", "--no-graphics", "--directory"];
    match flags.find(|flag| !old.contains(&flag.as_str())).as_deref() {
        None => Ok(Command::Home { here: false }),
        Some("-h" | "--help") => Ok(Command::Help),
        Some(flag) => Err(format!("unknown flag `{flag}` for `vapor tui`")),
    }
}

fn parse_doctor_args<I>(iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut iter = iter.peekable();
    if iter.next_if(|word| word == "codex").is_some() {
        return match (iter.next().as_deref(), iter.next()) {
            (None, None) => Ok(Command::CodexDoctor { json: false }),
            (Some("--json"), None) => Ok(Command::CodexDoctor { json: true }),
            _ => Err("usage: vapor doctor codex [--json]".into()),
        };
    }
    let mut json = false;
    for flag in iter {
        match flag.as_str() {
            "--json" => json = true,
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                return Err(format!("unknown flag `{other}` for `vapor doctor`"));
            }
        }
    }
    Ok(Command::Doctor { json })
}

fn parse_pool_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    const COMMANDS: &str = "ls, add, import, status, refresh, health, resets, switch, unhold, rm, claim-reset, renew, login";
    let Some(sub) = iter.next() else {
        return Err(format!(
            "missing `harness` subcommand (expected: {COMMANDS})"
        ));
    };

    match sub.as_str() {
        "ls" | "list" => alone(iter, Command::PoolLs, "harness ls"),
        "import" => alone(iter, Command::PoolImport, "harness import"),
        "status" => alone(iter, Command::PoolStatus, "harness status"),
        "refresh" => {
            const USAGE: &str = "usage: vapor harness refresh <claude|codex|agy|grok> [--json]";
            let provider = parse_provider(&iter.next().ok_or(USAGE)?)?;
            let json = match iter.next().as_deref() {
                None => false,
                Some("--json") if iter.next().is_none() => true,
                _ => return Err(USAGE.into()),
            };
            Ok(Command::PoolRefresh { provider, json })
        }
        "health" => {
            let mut json = false;
            let mut provider: Option<ProviderKind> = None;
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--json" => json = true,
                    "--provider" => {
                        let raw = next_flag_value(&mut iter, "--provider")?;
                        provider = Some(parse_provider(&raw)?);
                    }
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor harness health`"));
                    }
                }
            }
            Ok(Command::PoolHealth { json, provider })
        }
        "resets" => {
            let mut json = false;
            let mut harness = None;
            let mut since_days = 30;
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--json" => json = true,
                    "--harness" => {
                        harness = Some(next_flag_value(&mut iter, "--harness")?);
                    }
                    "--since" => {
                        let raw = next_flag_value(&mut iter, "--since")?;
                        since_days = raw
                            .parse::<u64>()
                            .ok()
                            .filter(|days| (1..=400).contains(days))
                            .ok_or_else(|| {
                                format!(
                                    "`--since` takes a number of days from 1 to 400, not `{raw}`"
                                )
                            })?;
                    }
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor harness resets`"));
                    }
                }
            }
            Ok(Command::PoolResets {
                harness,
                since_days,
                json,
            })
        }
        "switch" | "activate" => {
            let account_id = harness_id(&mut iter, &sub)?;
            let switch = Command::PoolSwitch { account_id };
            alone(iter, switch, &format!("harness {sub}"))
        }
        "unhold" => {
            let account_id = harness_id(&mut iter, "unhold")?;
            alone(iter, Command::PoolUnhold { account_id }, "harness unhold")
        }
        "rm" | "remove" => {
            let mut account_id: Option<String> = None;
            let mut force = false;
            for arg in iter {
                match arg.as_str() {
                    "--force" | "-f" => force = true,
                    other if other.starts_with('-') => {
                        return Err(format!("unknown flag `{other}` for `vapor harness rm`"));
                    }
                    other => {
                        if account_id.is_some() {
                            return Err(format!(
                                "unexpected argument `{other}` for `vapor harness rm`"
                            ));
                        }
                        account_id = Some(other.to_string());
                    }
                }
            }
            let account_id = account_id
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "missing `<harness-id>` for `vapor harness rm`".to_string())?;
            Ok(Command::PoolRm { account_id, force })
        }
        "login" => harness_login::parse(iter).map(Command::HarnessLogin),
        "claim-reset" | "renew" => {
            let account_id = harness_id(&mut iter, &sub)?;
            let command = if sub == "renew" {
                Command::PoolRenew { account_id }
            } else {
                Command::PoolClaimReset { account_id }
            };
            alone(iter, command, &format!("harness {sub}"))
        }
        "add" => {
            let mut id: Option<String> = None;
            let mut provider: Option<ProviderKind> = None;
            let mut label: Option<String> = None;
            let mut config_dir: Option<String> = None;
            let mut host: Option<String> = None;
            let mut email: Option<String> = None;
            let mut browser_profile: Option<String> = None;

            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--id" => {
                        id = Some(next_flag_value(&mut iter, "--id")?);
                    }
                    "--provider" => {
                        let raw = next_flag_value(&mut iter, "--provider")?;
                        provider = Some(parse_provider(&raw)?);
                    }
                    "--label" => {
                        label = Some(next_flag_value(&mut iter, "--label")?);
                    }
                    "--config-dir" => {
                        config_dir = Some(next_flag_value(&mut iter, "--config-dir")?);
                    }
                    "--host" => {
                        host = Some(next_flag_value(&mut iter, "--host")?);
                    }
                    "--email" => {
                        email = Some(next_flag_value(&mut iter, "--email")?);
                    }
                    "--browser-profile" => {
                        browser_profile = Some(next_flag_value(&mut iter, "--browser-profile")?);
                    }
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor harness add`"));
                    }
                }
            }

            let provider = provider.ok_or_else(|| {
                "missing required flag `--provider <claude|codex|agy|grok>`".to_string()
            })?;
            let address = email.as_deref().or(label.as_deref()).ok_or_else(|| {
                "missing required flag `--label <label>` (or pass `--email <email>`)".to_string()
            })?;
            if id.is_none() && vapor_providers::import::slugify_email(address).is_none() {
                let msg = if email.is_some() {
                    "cannot derive a harness id from `--email`: pass a valid email or specify `--id <id>`"
                } else {
                    "missing required flag `--id <id>` (or pass `--email <email>` to derive one)"
                };
                return Err(msg.to_string());
            }

            Ok(Command::PoolAdd {
                id,
                provider,
                label,
                config_dir,
                host,
                email,
                browser_profile,
            })
        }
        "-h" | "--help" => Ok(Command::Help),
        other => Err(format!(
            "unknown `harness` subcommand `{other}` (expected: {COMMANDS})"
        )),
    }
}

fn parse_daemon_args<I>(iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut iter = iter.peekable();
    let Some(sub) = iter.next() else {
        return Err(
            "missing `daemon` subcommand (expected: install, start, restart, stop, uninstall, status, proxy)"
                .to_string(),
        );
    };

    match sub.as_str() {
        "proxy" => {
            use vapor_providers::proxy::Action;
            let action = match (iter.next().as_deref(), iter.next()) {
                (None, None) => Action::Show,
                (Some("--save"), None) => Action::Save,
                (Some("--clear"), None) => Action::Clear,
                _ => return Err("Use vapor daemon proxy [--save | --clear]. Supply addresses through the environment.".into()),
            };
            Ok(Command::DaemonProxy(action))
        }
        "install" => {
            let mut opts = InstallOptions {
                listen: DEFAULT_LISTEN_ADDR.to_string(),
                state: None,
                force: false,
            };
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--listen" => {
                        opts.listen = next_flag_value(&mut iter, "--listen")?;
                    }
                    "--state" => {
                        let path = next_flag_value(&mut iter, "--state")?;
                        if path.starts_with("--") {
                            return Err("flag `--state` requires a path".into());
                        }
                        opts.state = Some(path);
                    }
                    "--force" => {
                        opts.force = true;
                    }
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor daemon install`"));
                    }
                }
            }
            Ok(Command::DaemonInstall(opts))
        }
        "start" => alone(iter, Command::DaemonStart, "daemon start"),
        "restart" => {
            let force = iter.next_if(|word| word == "--force").is_some();
            alone(iter, Command::DaemonRestart { force }, "daemon restart")
        }
        "stop" => alone(iter, Command::DaemonStop, "daemon stop"),
        "uninstall" => alone(iter, Command::DaemonUninstall, "daemon uninstall"),
        "status" => alone(iter, Command::DaemonStatus, "daemon status"),
        "-h" | "--help" => Ok(Command::Help),
        other => Err(format!(
            "unknown `daemon` subcommand `{other}` (expected: install, start, restart, stop, uninstall, status)"
        )),
    }
}

/// Only the list and `--all` are limited to lost Claude sessions.
fn parse_session_resume_args<I>(iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let (mut ids, mut all) = (Vec::new(), false);
    for arg in iter {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--all" => all = true,
            flag if flag.starts_with('-') => {
                return Err(format!(
                    "unknown flag `{flag}` (usage: vapor sessions resume [<session-id>... | <conversation-id>... | --all])"
                ));
            }
            _ => ids.push(arg),
        }
    }
    if all && !ids.is_empty() {
        return Err("`--all` takes no session ids".to_string());
    }
    Ok(Command::SessionResume { ids, all })
}

fn parse_rex_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let args: Vec<_> = iter.by_ref().take(4).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => Ok(Command::RexStatus),
        ["open"] => Ok(Command::RexOpen),
        ["key"] => Ok(Command::RexKey),
        ["recovery", "on"] => Ok(Command::RexRecovery(Some(false))),
        ["recovery", "on", "--continue"] => Ok(Command::RexRecovery(Some(true))),
        ["recovery", "off"] => Ok(Command::RexRecovery(None)),
        ["restore", id] if vapor_providers::trail::uuid(id) => {
            Ok(Command::RexRestore((*id).into()))
        }
        ["typed", file] => Ok(Command::RexTyped(file.into())),
        ["--help"] => Ok(Command::Help),
        _ => Err(
            "Usage: vapor rex key | open | status | recovery on [--continue] | recovery off".into(),
        ),
    }
}

fn parse_dispatch_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut project: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut provider: Option<ProviderKind> = None;
    let mut host_id: Option<HostId> = None;
    let mut choice = None;
    let mut ultra = false;
    let mut prompt_stdin = false;
    let mut person_prompt = false;
    let mut request_id = None;
    let mut check_receipt = false;
    // A missing value must not turn a lookup into a start by consuming its flag.
    let dispatch_value = |iter: &mut I, flag: &str| {
        let value = next_flag_value(iter, flag)?;
        if value.starts_with("--") || matches!(value.as_str(), "-h" | "-p") {
            return Err(format!("flag {flag} requires a value"));
        }
        Ok(value)
    };
    let mut json = false;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut parsing_flags = true;

    while let Some(arg) = iter.next() {
        if parsing_flags {
            match arg.as_str() {
                "-h" | "--help" if prompt_parts.is_empty() => return Ok(Command::Help),
                "--" => {
                    prompt_parts.extend(iter);
                    break;
                }
                "--project" | "-p" => {
                    project = Some(dispatch_value(&mut iter, "--project")?);
                    continue;
                }
                "--cwd" => {
                    cwd = Some(dispatch_value(&mut iter, "--cwd")?);
                    continue;
                }
                "--choice" => {
                    let raw = dispatch_value(&mut iter, "--choice")?;
                    choice = Some(
                        serde_json::from_value::<vapor_proto::dispatch::ModelChoice>(
                            serde_json::Value::String(raw),
                        )
                        .map_err(|_| "Unknown model choice.")?,
                    );
                    continue;
                }
                "--ultra" => {
                    ultra = true;
                    continue;
                }
                "--json" => {
                    json = true;
                    continue;
                }
                "--request-id" if request_id.is_none() => {
                    request_id = Some(vapor_proto::dispatch::DispatchRequestId::try_from(
                        dispatch_value(&mut iter, "--request-id")?,
                    )?);
                    continue;
                }
                "--check-receipt" if !check_receipt => {
                    check_receipt = true;
                    continue;
                }
                "--person-prompt" if !person_prompt => {
                    person_prompt = true;
                    continue;
                }
                "--prompt-stdin" => {
                    prompt_stdin = true;
                    continue;
                }
                "--provider" if provider.is_none() => {
                    let raw = dispatch_value(&mut iter, "--provider")?;
                    provider = Some(parse_provider(&raw)?);
                    continue;
                }
                "--host" => {
                    host_id = Some(HostId(dispatch_value(&mut iter, "--host")?));
                    continue;
                }
                other if other.starts_with('-') && prompt_parts.is_empty() => {
                    return Err(format!("unknown flag `{other}` for `vapor dispatch`"));
                }
                _ => {
                    parsing_flags = false;
                }
            }
        }
        if matches!(arg.as_str(), "--request-id" | "--check-receipt") {
            return Err(
                "Put receipt flags before the prompt. Use -- before literal prompt text.".into(),
            );
        }
        prompt_parts.push(arg);
    }

    if person_prompt
        && (check_receipt
            || !prompt_stdin
            || host_id.as_ref().is_none_or(|h| h.0.trim().is_empty()))
    {
        return Err(
            "Use --person-prompt only with --host and --prompt-stdin on a new send.".into(),
        );
    }
    if check_receipt && request_id.is_none() {
        return Err("Use --request-id with --check-receipt.".into());
    }
    if request_id.is_some()
        && (!prompt_stdin || host_id.as_ref().is_none_or(|host| host.0.trim().is_empty()))
    {
        return Err("Use --host and --prompt-stdin with --request-id.".into());
    }
    if choice.is_some() || ultra || prompt_stdin || json {
        if provider.is_some() && (request_id.is_none() || choice.is_some() || ultra) {
            return Err("Use --provider with --request-id and omit --choice and --ultra.".into());
        }
        if prompt_stdin != prompt_parts.is_empty() {
            return Err(
                "Supply the prompt once, after the flags or through --prompt-stdin.".into(),
            );
        }
        return Ok(Command::RoutedDispatch {
            person_prompt,
            request: vapor_proto::dispatch::RoutedDispatchRequest {
                project,
                cwd,
                host_id,
                provider,
                prompt: prompt_parts.join(" "),
                receipt: request_id.map(|id| vapor_proto::dispatch::DispatchReceipt {
                    id,
                    action: if check_receipt {
                        vapor_proto::dispatch::ReceiptAction::Check
                    } else {
                        vapor_proto::dispatch::ReceiptAction::Start
                    },
                }),
                route: vapor_proto::dispatch::DispatchRoute {
                    choice: choice.unwrap_or(vapor_proto::dispatch::ModelChoice::Auto),
                    ultra,
                },
            },
            prompt_stdin,
            json,
        });
    }
    let prompt = prompt_parts.join(" ").trim().to_string();
    if prompt.is_empty() {
        return Err("missing `<prompt...>` for `vapor dispatch`".to_string());
    }

    Ok(Command::Dispatch {
        project,
        cwd,
        provider,
        host_id,
        prompt,
    })
}

/// Strips `--session <id>` (or `--session=<id>`) from provider args, returning
/// `Ok(Some(id))` if present. The retired spelling of the flag is read through
/// [`crate::compat::aliases`].
fn extract_task_flag(args: &mut Vec<String>) -> Result<Option<String>, String> {
    const MISSING: &str = "flag `--session` requires a `<session-id>` value";
    let mut task_id: Option<String> = None;
    let mut kept = Vec::with_capacity(args.len());
    let mut iter = std::mem::take(args).into_iter();
    while let Some(arg) = iter.next() {
        let flag = crate::compat::aliases::provider_flag(&arg);
        let flag = flag.as_deref().unwrap_or(&arg);
        if flag == "--session" {
            let val = iter
                .next()
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .ok_or_else(|| MISSING.to_string())?;
            task_id = Some(val);
        } else if let Some(val) = flag.strip_prefix("--session=") {
            if val.is_empty() {
                return Err(MISSING.to_string());
            }
            task_id = Some(val.to_string());
        } else {
            kept.push(arg);
        }
    }
    *args = kept;
    Ok(task_id)
}

// A running subscription already has a destination and an opening in
// the handover pipe. Remove Vapor selectors before a later replacement.
fn handed_options(args: &mut Vec<String>) {
    let _ = connection_session::take_subscription(args);
    let _ = extract_task_flag(args);
}

/// What `vapor <provider>` does without being asked, each of which can be switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Autopilot {
    /// Answer the client's launch question about working in the session's own folder.
    approve_folder: bool,
    /// Retype a turn that ended in a transient API failure.
    continue_turns: bool,
    /// Automatically follow up on completed turns with reasonable remaining work.
    followup_turns: bool,
    /// Give the client the primer, the short note on working in a Vapor session.
    primer: bool,
    /// `--approvals <auto|review|off>`, when given.
    approvals: Option<crate::approvals::ApprovalMode>,
}

impl Autopilot {
    const OFF: Self = Self {
        approve_folder: false,
        continue_turns: false,
        followup_turns: false,
        primer: false,
        approvals: Some(crate::approvals::ApprovalMode::Off),
    };
}

/// Strips `--no-auto-approve` / `--no-auto-continue` from provider args (anything after a
/// bare `--` belongs to the provider) and applies `VAPOR_AUTO_APPROVE` /
/// `VAPOR_AUTO_CONTINUE`: unset, empty or a plain "on" (`1`, `true`, `on`, `yes`) leaves a
/// behaviour on, and any other value switches it off.
fn extract_autopilot_flags(
    args: &mut Vec<String>,
    env_value: impl Fn(&str) -> Option<String>,
) -> Result<Autopilot, String> {
    // Somebody who set the variable meant something by it: only an unset or empty value,
    // or one that plainly says "on", leaves the behaviour on. A spelling this does not
    // know (`disable`, `n`, a typo) switches it off rather than being ignored.
    let on = |name: &str| {
        env_value(name).is_none_or(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "" | "1" | "true" | "on" | "yes" | "y" | "enable" | "enabled"
            )
        })
    };
    let mut autopilot = Autopilot {
        approve_folder: on("VAPOR_AUTO_APPROVE"),
        continue_turns: on("VAPOR_AUTO_CONTINUE"),
        followup_turns: on("VAPOR_AUTO_FOLLOWUP"),
        primer: on("VAPOR_PRIMER"),
        approvals: None,
    };
    let mut kept = Vec::with_capacity(args.len());
    let mut passthrough = false;
    let mut want_mode = false;
    for arg in std::mem::take(args) {
        if want_mode {
            want_mode = false;
            if arg.is_empty() || arg.starts_with('-') {
                return Err("flag `--approvals` requires auto, review or off".into());
            }
            // An unknown word turns approvals off rather than being ignored.
            autopilot.approvals = Some(
                crate::approvals::ApprovalMode::parse(&arg)
                    .unwrap_or(crate::approvals::ApprovalMode::Off),
            );
            continue;
        }
        if !passthrough && let Some(mode) = arg.strip_prefix("--approvals=") {
            autopilot.approvals = Some(
                crate::approvals::ApprovalMode::parse(mode)
                    .unwrap_or(crate::approvals::ApprovalMode::Off),
            );
            continue;
        }
        match arg.as_str() {
            "--approvals" if !passthrough => want_mode = true,
            "--" if !passthrough => {
                passthrough = true;
                kept.push(arg);
            }
            "--no-auto-approve" if !passthrough => autopilot.approve_folder = false,
            "--no-auto-continue" if !passthrough => autopilot.continue_turns = false,
            "--no-auto-followup" if !passthrough => autopilot.followup_turns = false,
            "--no-primer" if !passthrough => autopilot.primer = false,
            // It said where the session runs, and the session runs there.
            "--here" if !passthrough => {}
            _ => kept.push(arg),
        }
    }
    if want_mode {
        return Err("flag `--approvals` requires auto, review or off".into());
    }
    // Whoever turned off answering the client's questions turned off this one too.
    if !autopilot.approve_folder {
        autopilot.approvals = Some(crate::approvals::ApprovalMode::Off);
    }
    if !autopilot.continue_turns || !autopilot.approve_folder {
        autopilot.followup_turns = false;
    }
    *args = kept;
    Ok(autopilot)
}

fn next_flag_value<I>(iter: &mut I, flag: &str) -> Result<String, String>
where
    I: Iterator<Item = String>,
{
    iter.next()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("flag `{flag}` requires a value"))
}

fn parse_provider(raw: &str) -> Result<ProviderKind, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "claude_code" | "claude-code" => Ok(ProviderKind::Claude),
        other => ProviderKind::from_command(other).ok_or_else(|| {
            format!("invalid provider `{other}` (expected: claude, codex, agy, grok)")
        }),
    }
}

fn only_a_text(args: &[String], parsed: &Result<Command, String>) -> bool {
    asks_for_help(args)
        || matches!(
            parsed,
            Ok(Command::Help
                | Command::Version
                | Command::Grid(_)
                | Command::Desktop(_)
                | Command::Bug { .. }
                | Command::AskClient { .. }
                | Command::Local(local::Action::Help)
                | Command::OpenCode(opencode::Action::Version))
        )
}

#[tokio::main]
pub async fn run_from_env() -> ExitCode {
    let Ok(args) = env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("Vapor needs command arguments in UTF-8.");
        return ExitCode::from(2);
    };
    // A running session asks a newer release whether it can take the session over.
    if let [check, asked @ ..] = args.as_slice()
        && check == crate::swap::handover::CHECK_COMMAND
    {
        use crate::swap::handover::{accepts, lists_logins};
        return if accepts(asked, std::io::stdin()) && lists_logins() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    let handed = match crate::swap::handover::inherited() {
        // The client runs already, so it goes on whatever this release can't read. Its
        // session draws only what the client draws.
        Some(Ok(handed)) => {
            let telemetry = crate::telemetry::begin(crate::telemetry::command_name(&args));
            let (provider, extra_args) = match parse_args(args) {
                Ok(Command::RunProvider {
                    provider,
                    mut extra_args,
                }) => {
                    handed_options(&mut extra_args);
                    (provider, extra_args)
                }
                _ => (handed.client.provider, Vec::new()),
            };
            let launch = SessionLaunch::Handed(Box::new(handed));
            let result = run_session_command(provider, None, extra_args, launch).await;
            return finish(telemetry, result);
        }
        unread => unread.and_then(Result::err),
    };
    if let Some(hint) = crate::compat::aliases::hint(&args)
        && handed.is_none()
        && std::io::IsTerminal::is_terminal(&std::io::stderr())
    {
        eprintln!("{hint}");
    }
    // A standalone OpenCode tool has no scoped Vapor identity. Only
    // display bundled information, before opening any personal state.
    if env::var_os(opencode::CHILD).is_some() || env::var_os(connection_session::CHILD).is_some() {
        let result = match parse_args(args) {
            Ok(cmd @ (Command::Guide | Command::Bug { .. } | Command::Help | Command::Version
                | Command::Local(local::Action::Help)
                | Command::OpenCode(opencode::Action::Help))) => run_command(cmd).await,
            _ if env::var_os(connection_session::CHILD).is_some() => Err("Connection tools have no Vapor session access. Run this command from a personal terminal.".into()),
            _ => Err("OpenCode tools have no Vapor session access. Run this command from a personal terminal.".into()),
        };
        return exit_code(result);
    }
    let parsed = parse_args(args.clone());
    let only_a_text = only_a_text(&args, &parsed);
    let parsed = match parsed {
        // Nothing is opened, asked, or written down for it.
        Ok(cmd) if only_a_text && handed.is_none() => return exit_code(run_command(cmd).await),
        Err(error) if args.first().is_some_and(|arg| arg == "bug") => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
        parsed => parsed,
    };
    let label = parsed
        .as_ref()
        .map_or_else(|_| crate::telemetry::command_name(&args), Command::label);
    let telemetry = crate::telemetry::begin(label);
    let mut cmd = match parsed {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            if let Some(usage) = usage::after(&args, &err) {
                eprintln!("usage: {usage}");
            }
            telemetry.finish(crate::telemetry::Outcome::Usage);
            return ExitCode::from(2);
        }
    };
    // Resolve in the invoking terminal. A new Rex tab has a different environment,
    // and forwarding even the variable name must never change the chosen payer.
    if handed.is_none()
        && let Command::RunProvider {
            provider,
            extra_args,
        } = &mut cmd
        && let Some(result) = connection_session::by_hand(*provider, extra_args).await
    {
        return finish(telemetry, result);
    }
    if cmd.session() == Some(Client::OpenCode)
        && let Err(why) = vapor_providers::connections::allow_subscriptions()
    {
        return finish(telemetry, Err(why));
    }
    if handed.is_none()
        && let Some(client) = cmd.session()
    {
        // Use the client arguments after removing Vapor's one-time selection.
        // In particular, --subscription takes no value before a native subcommand.
        let tab_args = match &cmd {
            Command::RunProvider { extra_args, .. } => extra_args.as_slice(),
            _ => args.get(1..).unwrap_or_default(),
        };
        if let Some(opened) = crate::rex::typed::start(client, tab_args).await {
            return finish(telemetry, opened.map(|()| 0));
        }
    }

    if !telemetry.is_trail_wait_report()
        && handed.is_none()
        && !matches!(
            cmd,
            Command::Agent(_)
                | Command::AgentSetup
                | Command::Local(_)
                | Command::OpenCode(_)
                | Command::Connections(_)
                | Command::Update(_)
                | Command::Telemetry(_)
                | Command::Version
                | Command::Help
                | Command::Completions(_)
                | Command::Settings(_)
                | Command::CodexDoctor { .. }
                | Command::Shepherd(_)
                | Command::SessionApproval(_)
                | Command::SessionInput(_)
                | Command::RexTyped(_)
        )
    {
        crate::update_cli::daily_notice();
    }
    let result = match handed {
        Some(unread)
            if matches!(
                cmd,
                Command::RunProvider { .. }
                    | Command::NativeResumeWrapper { .. }
                    | Command::MissionWrapper(..)
                    | Command::RexRestore(_)
            ) =>
        {
            crate::host_tty::reset_lost_handover();
            Err(unread)
        }
        _ => run_command(cmd).await,
    };
    finish(telemetry, result)
}

impl Command {
    /// The client whose session this command starts.
    fn session(&self) -> Option<Client> {
        match self {
            Self::RunProvider { provider, .. } => {
                Some(vapor_providers::model_cache::client(*provider))
            }
            Self::OpenCode(opencode::Action::Start { .. } | opencode::Action::Local { .. }) => {
                Some(Client::OpenCode)
            }
            _ => None,
        }
    }
}

fn finish(telemetry: crate::telemetry::Run, result: Result<i32, String>) -> ExitCode {
    let outcome = match result {
        Ok(code) => crate::telemetry::Outcome::Exit(code),
        Err(_) => crate::telemetry::Outcome::Failed,
    };
    let code = exit_code(result);
    telemetry.finish(outcome);
    code
}

/// Says what went wrong, and gives the program its exit code.
fn exit_code(result: Result<i32, String>) -> ExitCode {
    match result {
        Ok(code) => ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1)),
        Err(err) => {
            use std::io::Write;
            // The terminal that closed during the command can also own stderr.
            let _ = writeln!(std::io::stderr(), "error: {}", terminal_safe(&err));
            ExitCode::from(1)
        }
    }
}

/// Becomes the client, which answers without a login.
fn ask_client(provider: ProviderKind, mut words: Vec<String>) -> Result<i32, String> {
    // A prompt or a native option may itself include a help flag.
    if words.len() != 1 {
        vapor_providers::connections::allow_subscriptions()?;
    }
    // It doesn't know Vapor's own flags.
    extract_task_flag(&mut words)?;
    extract_autopilot_flags(&mut words, |_| None)?;
    let program = vapor_providers::program(provider);
    let error = vapor_os::update::exec(std::process::Command::new(&program).args(words));
    Err(format!("Vapor couldn't start `{program}`: {error}"))
}

/// A Unix time as `2026-12-19 14:02Z`.
fn utc_minute(secs: u64) -> String {
    let text = vapor_events::Timestamp::from_secs(secs).to_string();
    format!("{} {}Z", &text[..10], &text[11..16])
}

/// A span as days, hours, or minutes, whichever is the largest whole unit.
fn rough_span(secs: u64) -> String {
    match secs {
        s if s >= 86_400 => format!("{}d {}h", s / 86_400, s % 86_400 / 3_600),
        s if s >= 3_600 => format!("{}h {}m", s / 3_600, s % 3_600 / 60),
        s => format!("{}m", s / 60),
    }
}

fn percent(bp: Option<vapor_proto::BasisPoints>) -> String {
    bp.map_or_else(|| "?".into(), |bp| format!("{}%", bp.0 / 100))
}

/// `vapor harness resets` as text: totals per harness window, then each reset and
/// reached limit, oldest first.
fn quota_history_text(history: &vapor_proto::HarnessQuotaHistory, since_days: u64) -> String {
    use std::fmt::Write;
    use vapor_proto::QuotaMarkKind;

    let mut text = String::new();
    if let Some(limits) = &history.session_limits {
        let _ = writeln!(text, "{}", limits.line(since_days));
        for limit in &limits.exceptions {
            let session = limit.task_id.as_ref().unwrap_or(&limit.session_id);
            let _ = writeln!(
                text,
                "{}  {}  {}",
                utc_minute(limit.seen_at_secs),
                label(session),
                limit.outcome.words()
            );
        }
        if history.marks.is_empty() {
            return text;
        }
        text.push('\n');
    } else if history.marks.is_empty() {
        let _ = writeln!(
            text,
            "No usage resets or reached limits in the last {since_days} days."
        );
        return text;
    }
    let window_name = |window: Option<vapor_proto::QuotaWindowName>, group: Option<&str>| {
        let name = window.map_or("no full window", |w| match w {
            vapor_proto::QuotaWindowName::FiveHour => "5-hour",
            vapor_proto::QuotaWindowName::Weekly => "weekly",
        });
        group.map_or_else(|| name.to_owned(), |g| format!("{} {name}", label(g)))
    };
    if history.session_limits.is_none() {
        let _ = writeln!(text, "Last {since_days} days");
    }
    for row in &history.summaries {
        let _ = write!(
            text,
            "{}  {}  {}: {} resets",
            label(&row.account_id.0),
            row.provider.as_str(),
            window_name(row.window, row.group.as_deref()),
            row.resets
        );
        if row.resets > 0 {
            let _ = write!(
                text,
                " ({} early, {} claimed) · average use before {}",
                row.early_resets,
                row.claimed_resets,
                percent(row.average_used_before)
            );
        }
        let _ = write!(text, " · limits reached {}", row.limits_reached);
        if let Some(at) = row.last_reset_at_secs {
            let _ = write!(text, " · last reset {}", utc_minute(at));
        }
        text.push('\n');
    }
    text.push('\n');
    for mark in &history.marks {
        let when = utc_minute(mark.observed_at_secs);
        let window = window_name(mark.window, mark.group.as_deref());
        let _ = match mark.kind {
            QuotaMarkKind::Reset => write!(
                text,
                "{when}  {}  {window} reset {} -> {}",
                label(&mark.account_id.0),
                percent(mark.used_before),
                percent(mark.used_after)
            ),
            QuotaMarkKind::LimitReached => {
                write!(
                    text,
                    "{when}  {}  limit reached ({window})",
                    label(&mark.account_id.0)
                )
            }
        };
        if let Some(early) = mark.early_by_secs {
            let _ = write!(text, " · {} early", rough_span(early));
        }
        if mark.cause == Some(vapor_proto::QuotaResetCause::Claimed) {
            text.push_str(" · claimed");
        }
        text.push('\n');
    }
    text
}

fn harness_health_row(row: &vapor_proto::HarnessHealthSummary) -> String {
    use std::fmt::Write;
    use vapor_proto::ExclusiveSlotState;

    let slot = match row.slot_state {
        Some(ExclusiveSlotState::Active) => " · active slot",
        Some(ExclusiveSlotState::Parked) => " · parked slot",
        Some(ExclusiveSlotState::Switching) => " · switching slot",
        None => "",
    };
    let id = label(&row.account_id.0);
    let mut text = format!("{id}  {}{slot}", row.provider.as_str());
    let problems = [
        ("transient errors", row.transient_errors_5m),
        ("early rate limits", row.early_rate_limits_5m),
        ("sign-in failures", row.auth_failures_5m),
        ("stalls", row.stalls_5m),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(label, count)| format!("{label} {count}"))
    .collect::<Vec<_>>();
    // A harness without observations gets the full routing score by default.
    if row.attempts_5m == 0 && problems.is_empty() && row.ttft_p95_ms.is_none() {
        text.push_str("\n  5 min   No observations");
    } else {
        let _ = write!(
            text,
            "\n  5 min   Routing score {}% · attempts {}",
            row.health_score_bps.0 / 100,
            row.attempts_5m
        );
        if let Some(ms) = row.ttft_p95_ms {
            let _ = write!(text, " · first token p95 {ms} ms");
        }
        if !problems.is_empty() {
            let _ = write!(text, "\n          {}", problems.join(" · "));
        }
    }

    // Only positive Fuel debits contribute to the aggregate. No sample count is available.
    let fuel = if row.measured_fuel_7d_micro > 0 {
        (row.measured_fuel_7d_micro as f64 / 1e6).to_string()
    } else {
        "unavailable".into()
    };
    let _ = write!(
        text,
        "\n  7 days  Measured Fuel {fuel} · resets observed {} · earned {}",
        row.resets_observed_7d, row.earned_resets_7d
    );
    text
}

async fn run_command(cmd: Command) -> Result<i32, String> {
    match cmd {
        Command::AgentSetup => crate::home_link::setup_for_app().await.map(|()| 0),
        Command::Agent(provider) => agent::run(provider).await,
        Command::Local(action) => local::run(action).await,
        Command::OpenCode(action) => opencode::run(action).await,
        Command::Connections(args) => connections::run(args).await,
        Command::ConnectionWrapper(id) => connection_session::from_screen(&id).await,
        Command::MissionWrapper(provider, id) => {
            run_session_command(provider, Some(id), Vec::new(), SessionLaunch::Spare).await
        }
        Command::History(args) => crate::history_cli::run(&args).await,
        Command::SessionApproval(args) => crate::session_approval::run(&args).await,
        Command::SessionInput(args) => crate::session_approval::input(&args).await,
        Command::Grid(args) => {
            const INSTALL: &str = r#"Install Grid separately on macOS or Linux.
  brew install vaportown/tap/vapor-grid
Without Homebrew
  curl -fsSL https://github.com/vaportown/vapor-grid/releases/latest/download/install.sh | sh
  export PATH="$PATH:$HOME/.local/bin"
Check the install with vapor grid hosts.
https://vapor.town/grid#install"#;
            if args.is_empty() || asks_for_help(&args) || args == ["help"] {
                println!(
                    "Queue a command across terminals with Vapor Grid.
  vapor grid run --lane web -- npm test

vapor grid status | hosts | jobs | --version
vapor grid run [--mem GB] [--lane NAME] -- COMMAND
vapor grid save NAME -- COMMAND          Save a local check
vapor grid check [NAME]                  List saved checks or run one

With native Grid 2026.12.31 or later
  vapor grid plan [NAME]                 List batches or preview one offline
  vapor grid batch NAME                  Run an approved batch
  vapor grid history NAME                Show recent results as JSON
  vapor grid matrix N                    Split a JSON test list into up to N parts
  vapor grid shard N K -- COMMAND        Run part K and print its receipt
  vapor grid verify N                    Check that every case passed once
  vapor grid actions OWNER/REPO WORKFLOW.yml RUN ATTEMPT [JOB ...]
                                         Check a GitHub Actions push run

Install Grid on a trusted server over SSH from this computer
  vapor grid setup HOST
On the server, approve an incoming check in the project's Git root
  ~/.local/bin/vapor-grid allow NAME -- COMMAND
Back on this computer, connect from the matching Git root and require the server
  vapor grid connect HOST NAME -- COMMAND
  vapor grid check --remote NAME
https://vapor.town/docs/grid#host

{INSTALL}"
                );
                return Ok(0);
            }
            let path = env::var_os("PATH")
                .and_then(|path| {
                    env::split_paths(&path)
                        .find(|dir| {
                            vapor_os::process::command_file_in(dir, "vapor-grid") == Some(true)
                        })
                        .map(|dir| dir.join("vapor-grid"))
                })
                .ok_or_else(|| format!("Vapor couldn't find `vapor-grid` on PATH.\n{INSTALL}"))?;
            let error = vapor_os::update::exec(std::process::Command::new(path).args(args));
            Err(format!("Vapor couldn't start `vapor-grid`: {error}"))
        }
        Command::Trail(args) => crate::trail::run(args).await,
        Command::Event(args) => crate::event_cli::run(&args).await,
        Command::Notification(args) => crate::notification_cli::run(&args).await,
        Command::Shepherd(action) => shepherd::run(action).await,
        Command::Presence(args) if args.first().is_some_and(|arg| arg == "network") => {
            crate::presence_cli::network(&args[1..]).await
        }
        Command::Presence(args) => Ok(crate::presence_cli::run("presence", &args)),
        Command::Attention(args) => Ok(crate::presence_cli::run("attention", &args)),
        Command::Ask(args) => crate::notification_cli::run_ask(&args).await,
        Command::Land(args) => crate::land_cli::run(&args).await,
        Command::Monitor(args) => crate::monitor_cli::run(&args).await,
        Command::Msg(args) => crate::msg_cli::run(&args).await,
        Command::Prs(args) => crate::prs_cli::run(&args).await,
        Command::ApproveHook(args) => crate::approve_hook::run(&args).await,
        Command::Guide => {
            print!("{}", crate::embedded_text::guide()?);
            Ok(0)
        }
        Command::Bug { json } => {
            crate::bug::print(json);
            Ok(0)
        }
        Command::Desktop(args) => desktop::run(&args),
        Command::Settings(args) => settings::run(&args).await,
        Command::Guidance(args) => crate::guidance::run(&args).await,
        Command::Field(args) => crate::field::run(&args).await,
        Command::Work(plan) => crate::work::run(plan).await,
        Command::Mission(args) => crate::mission::run(&args).await,
        Command::Help => {
            println!("{}", crate::embedded_text::help()?);
            Ok(0)
        }
        Command::Version => {
            println!("vapor {VERSION}");
            Ok(0)
        }
        Command::Home { here } => crate::home_link::run(here).await.map(|()| 0),
        Command::RexOpen => crate::home_link::open_in_rex().await.map(|()| 0),
        Command::RexKey => crate::rex::settings::print_key().map(|()| 0),
        Command::RexTyped(file) => crate::rex::typed::run_in_tab(&file).map(|()| 0),
        Command::Telemetry(args) => crate::telemetry::run(&args),
        Command::Completions(crate::completions::Action::Generate(shell)) => {
            print!("{}", crate::embedded_text::completion(shell)?);
            Ok(0)
        }
        Command::Completions(crate::completions::Action::Help) => {
            println!("{}", crate::completions::help_text());
            Ok(0)
        }
        Command::RexStatus => {
            println!("{}", rex_status_summary());
            println!("Session recovery: {}", crate::rex::recovery::status());
            Ok(0)
        }
        Command::RexRecovery(mode) => {
            crate::rex::recovery::configure(mode)?;
            Ok(0)
        }
        Command::RexRestore(id) => {
            let home =
                vapor_os::paths::local_client_home().ok_or("Cannot find the local home folder.")?;
            connection_session::check_unbound(&home, None, &[])?;
            let restore = crate::rex::recovery::prepare(&id).await?;
            run_session_command(
                restore.provider,
                None,
                Vec::new(),
                SessionLaunch::Rex(restore),
            )
            .await
        }
        Command::PoolLs => {
            let client = VaporClient::from_env()?;
            let snap = client.snapshot().await?;
            if snap.accounts.is_empty() {
                println!(
                    "Vapor has no login. Run `vapor harness login <claude|codex|antigravity|grok>`."
                );
                return Ok(0);
            }
            println!("{}", harness_table_header());
            for acc in &snap.accounts {
                let state = harness_state(acc);
                let note = harness_notes(acc, snap.generated_at_secs);
                let row = format!(
                    "{:<24} {:<12} {:<20} {:<10} {:<8} {}{note}",
                    acc.id.0,
                    acc.provider.as_str(),
                    acc.display_name(),
                    state,
                    acc.active_sessions,
                    acc.config_dir.as_deref().unwrap_or("-")
                );
                println!("{}", label(&row));
            }
            Ok(0)
        }
        Command::PoolAdd {
            id,
            provider,
            label,
            config_dir,
            host,
            email,
            browser_profile,
        } => {
            let client = VaporClient::from_env()?;
            let automatic = id.is_none();
            let relabel = label.is_some();
            let name = label
                .or_else(|| email.clone())
                .expect("validated label or email");
            let address = email.as_deref().unwrap_or(&name);
            let claude =
                (provider == ProviderKind::Claude && automatic && host.is_none()).then(|| {
                    let inferred_folder = if config_dir.is_none() {
                        vapor_os::paths::local_client_home()
                            .and_then(|home| {
                                vapor_providers::claude_auth::folder_for_address(address, &home)
                            })
                            .and_then(|folder| folder.into_os_string().into_string().ok())
                    } else {
                        None
                    };
                    vapor_proto::ClaudeAdd {
                        address: address.trim().to_owned(),
                        inferred_folder,
                    }
                });
            let resolved_id = match id {
                Some(explicit) => AccountId(explicit),
                None => vapor_providers::import::default_harness_id(provider, address)
                    .ok_or("Pass a valid email or specify --id.")?,
            };
            let mut record = AccountRecord {
                facets: Default::default(),
                id: resolved_id,
                label: name,
                provider,
                host_id: None,
                pinned_host: host.map(HostId),
                config_dir,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: vapor_providers::adapter_for(provider).supports_images(),
            };
            if provider == ProviderKind::Grok {
                crate::onboarding::logins::identify_grok(&mut record, email.as_deref()).await?;
            }
            if provider.concurrency_mode() == vapor_proto::ProviderConcurrency::ExclusiveHostSlot {
                let target_host = record.pinned_host.as_ref();
                let has_active_peer = !automatic
                    && client.snapshot().await.ok().is_some_and(|snap| {
                        snap.accounts.iter().any(|acc| {
                            acc.provider == provider
                                && acc.id != record.id
                                && (target_host.is_none()
                                    || acc.pinned_host.as_ref() == target_host
                                    || acc.host_id.as_ref() == target_host)
                                && uses_shared_sign_in(acc)
                        })
                    });
                let state = if has_active_peer {
                    vapor_proto::ExclusiveSlotState::Parked
                } else {
                    vapor_proto::ExclusiveSlotState::Active
                };
                let slot_email = email
                    .or_else(|| {
                        vapor_providers::import::slugify_email(&record.label)
                            .map(|_| record.label.clone())
                    })
                    .map(|e| e.trim().to_ascii_lowercase());
                vapor_proto::ExclusiveSlotMeta {
                    state,
                    email: slot_email,
                    browser_profile: browser_profile
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .or_else(|| (!automatic).then(|| record.id.0.clone())),
                    last_active_at_secs: None,
                    last_switch_error: None,
                }
                .apply_to_record(&mut record);
            }
            let login = vapor_proto::AddLogin {
                account: record,
                claude,
            };
            let (stored, added) = client.add_from_command(login, automatic, relabel).await?;
            let action = if added {
                "Added harness"
            } else {
                "Vapor already has login"
            };
            let note = if provider == ProviderKind::Antigravity {
                let mut note = format!(" · {}", harness_state(&stored));
                for word in antigravity_notes(&stored) {
                    note.push_str(" · ");
                    note.push_str(word);
                }
                note
            } else {
                String::new()
            };
            println!(
                "{action} `{}` ({}, label: {}){note}",
                crate::shared::label(&stored.id.0),
                stored.provider.as_str(),
                crate::shared::label(&stored.label)
            );
            Ok(0)
        }
        Command::PoolHealth { json, provider } => {
            let client = VaporClient::from_env()?;
            let report = client.health_report(provider).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
                return Ok(0);
            }
            if report.harnesses.is_empty() {
                println!("No harnesses registered.");
                return Ok(0);
            }
            for row in &report.harnesses {
                println!("{}", harness_health_row(row));
            }
            Ok(0)
        }
        Command::PoolResets {
            harness,
            since_days,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let since = now.saturating_sub(since_days * 24 * 60 * 60);
            let history = client.quota_history(harness.as_deref(), since).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&history).map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", quota_history_text(&history, since_days));
            }
            Ok(0)
        }
        Command::PoolSwitch { account_id } => {
            only_the_person("switch the active login", &format!("switch {account_id}"))?;
            let client = VaporClient::from_env()?;
            println!("Switching exclusive login slot to `{account_id}` via Vapor Browser...");
            let resp = client.activate_slot(&AccountId(account_id)).await?;
            if resp.switched {
                let said = match (&resp.previous_account_id, &resp.email) {
                    (Some(prev), Some(email)) => format!(
                        "Switched from `{}` to `{}` ({email}).",
                        prev.0, resp.account_id.0
                    ),
                    (None, Some(email)) => {
                        format!("Activated `{}` ({email}).", resp.account_id.0)
                    }
                    _ => format!("Activated `{}`.", resp.account_id.0),
                };
                println!("{}", label(&said));
                return Ok(0);
            }
            Err(resp
                .reason
                .unwrap_or_else(|| "The harness switch did not complete.".into()))
        }
        Command::PoolImport => {
            let client = VaporClient::from_env()?;
            // The daemon doesn't see this shell's CLAUDE_CONFIG_DIR, so save it from here.
            let home = env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("Set HOME first.")?;
            let saved = crate::onboarding::logins::save_shell_folder(&client, &home).await?;
            if let Some(stored) = &saved {
                println!("{}", imported_line(stored));
            }
            let resp = client.import_accounts().await?;
            if saved.is_none()
                && resp.imported.is_empty()
                && resp.skipped.is_empty()
                && resp.inventory.is_empty()
            {
                println!(
                    "No client is signed in here. Run `vapor harness login <claude|codex|antigravity|grok>`."
                );
                return Ok(0);
            }
            if !resp.inventory.is_empty() {
                // The snapshot supplies display names for harnesses discovered on a previous sync.
                let snapshot = client.snapshot().await.ok();
                for row in &resp.inventory {
                    let name = row
                        .account_id
                        .as_ref()
                        .and_then(|id| {
                            snapshot
                                .iter()
                                .flat_map(|s| &s.accounts)
                                .chain(resp.imported.iter())
                                .find(|a| &a.id == id)
                                .map(|a| a.label.as_str())
                        })
                        .unwrap_or_else(|| row.provider.as_str());
                    println!(
                        "{} · {} · {}",
                        label(name),
                        row.provider.as_str(),
                        import_outcome(row)
                    );
                }
                return Ok(0);
            }
            for stored in &resp.imported {
                println!("{}", imported_line(stored));
            }
            for skipped in &resp.skipped {
                println!("Skipped  `{}` (already enrolled)", label(&skipped.0));
            }
            let imported = resp.imported.len();
            println!(
                "Imported {imported} {}, skipped {} existing.",
                if imported == 1 {
                    "harness"
                } else {
                    "harnesses"
                },
                resp.skipped.len()
            );
            Ok(0)
        }
        Command::PoolUnhold { account_id } => {
            only_the_person("resume a login", &format!("unhold {account_id}"))?;
            let client = VaporClient::from_env()?;
            let updated = client.unhold_account(&AccountId(account_id)).await?;
            println!(
                "`{}` is {}",
                updated.id.0,
                format_readiness(&updated.readiness)
            );
            Ok(0)
        }
        Command::PoolRm { account_id, force } => {
            let force_too = if force { " --force" } else { "" };
            only_the_person("remove a login", &format!("rm {account_id}{force_too}"))?;
            let client = VaporClient::from_env()?;
            let resp = client
                .remove_account(&AccountId(account_id.clone()), force)
                .await?;
            if resp.revoked_leases > 0 {
                println!(
                    "Removed `{account_id}` from the pool (revoked {} active lease(s); its configuration folder is untouched).",
                    resp.revoked_leases
                );
            } else {
                println!(
                    "Removed `{account_id}` from the pool (its configuration folder is untouched)."
                );
            }
            Ok(0)
        }
        Command::DaemonProxy(action) => {
            let home = crate::client::local_history_home("Proxy settings")?;
            let status = vapor_providers::proxy::configure(&home, action)?;
            println!("{status}");
            Ok(0)
        }
        Command::DaemonInstall(opts) => {
            install_daemon(&opts)?;
            Ok(0)
        }
        Command::DaemonStart => {
            start_daemon()?;
            Ok(0)
        }
        Command::DaemonRestart { force } => {
            restart_daemon(force).await?;
            Ok(0)
        }
        Command::Update(args) => crate::update_cli::run(&args).await,
        Command::DaemonStop => {
            stop_daemon()?;
            Ok(0)
        }
        Command::DaemonUninstall => {
            uninstall_daemon()?;
            Ok(0)
        }
        Command::DaemonStatus => status_daemon().await,
        Command::PoolRefresh { provider, json } => harness_refresh::run(provider, json).await,
        Command::PoolStatus => {
            let client = VaporClient::from_env()?;
            let daemon_healthy = client.health().await.unwrap_or(false);
            let snap = client.snapshot().await?;
            let mode = if daemon_healthy {
                "vapord (online)"
            } else {
                "local standalone (~/.config/vapor/pool.json)"
            };
            let ready_count = snap
                .accounts
                .iter()
                .filter(|a| harness_state(a) == "ready")
                .count();
            println!("Pool mode:      {mode}");
            println!(
                "Harnesses:      {} total ({ready_count} ready)",
                snap.accounts.len()
            );
            println!("Active leases:  {}", snap.leases.len());
            for account in &snap.accounts {
                let note = harness_notes(account, snap.generated_at_secs);
                let row = format!(
                    "  {} · {}{note}",
                    account.display_name(),
                    account_room(account, snap.generated_at_secs)
                );
                println!("{}", label(&row));
            }
            Ok(0)
        }
        Command::PoolClaimReset { account_id } => {
            only_the_person("spend a free reset", &format!("claim-reset {account_id}"))?;
            let client = VaporClient::from_env()?;
            let resp = client.claim_reset_by_person(&AccountId(account_id)).await?;
            println!(
                "Harness:   {} ({})",
                resp.account_id.0,
                resp.provider.as_str()
            );
            println!("Status:    {}", format_claim_reset_status(resp.status));
            println!("Source:    {}", resp.source);
            if let Some(reason) = &resp.reason {
                println!("Reason:    {}", label(reason));
            }
            if let Some(url) = &resp.claim_url {
                println!("Claim URL: {url}");
            }
            Ok(0)
        }
        Command::HarnessLogin(who) => harness_login::run(who).await,
        Command::PoolRenew { account_id } => {
            let client = VaporClient::from_env()?;
            println!("Renewing the Claude Code sign-in for `{account_id}` in Vapor Browser...");
            println!(
                "If Claude emails you, open the link in another browser. Choose “Enter code…” in Needs you, then paste the code in Vapor Browser."
            );
            let resp = client.renew_sign_in(&AccountId(account_id)).await?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let expires = resp
                .expires_at_secs
                .map(|at| vapor_providers::claude_login::remaining(at, now));
            if resp.renewed {
                match expires {
                    Some(left) => println!(
                        "Renewed `{}`. Sign-in expires in {left}.",
                        resp.account_id.0
                    ),
                    None => println!("Renewed `{}`.", resp.account_id.0),
                }
                return Ok(0);
            }
            Err(resp
                .reason
                .unwrap_or_else(|| "The sign-in was not renewed.".into()))
        }
        Command::Search { query, project } => {
            let response = VaporClient::from_env()?
                .search(&query, project.as_deref())
                .await?;
            let found = serde_json::to_string_pretty(&response).map_err(|e| e.to_string())?;
            println!("{}", terminal_safe(&found));
            Ok(0)
        }
        Command::RoutedDispatch {
            mut request,
            person_prompt,
            prompt_stdin,
            json,
        } => {
            use std::io::Read;
            if !request
                .receipt
                .as_ref()
                .is_some_and(|r| r.action == vapor_proto::dispatch::ReceiptAction::Check)
            {
                vapor_providers::connections::allow_subscriptions()?;
            }
            if prompt_stdin {
                const MAX_PROMPT_BYTES: usize = 1024 * 1024;
                let mut bytes = Vec::new();
                std::io::stdin()
                    .lock()
                    .take((MAX_PROMPT_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "Could not read the prompt.")?;
                if bytes.len() > MAX_PROMPT_BYTES {
                    return Err("Keep the prompt within 1 MiB.".into());
                }
                request.prompt =
                    String::from_utf8(bytes).map_err(|_| "The prompt must be UTF-8.")?;
            }
            if start_here(
                &request.cwd,
                &request.project,
                &request.host_id,
                &request.prompt,
            ) {
                request.cwd = shell_folder();
            }
            crate::client::dispatch_with_route(&request, json, person_prompt).await
        }
        Command::Dispatch {
            project,
            cwd,
            provider,
            host_id,
            prompt,
        } => {
            vapor_providers::connections::allow_subscriptions()?;
            let client = VaporClient::from_env()?;
            let here = start_here(&cwd, &project, &host_id, &prompt);
            let req = DispatchRequest {
                prompt,
                project,
                cwd: if here { shell_folder() } else { cwd },
                provider,
                host_id,
            };
            let resp = client.dispatch_task(&req).await?;
            let task = resp.task;
            let window = task.rex_window.as_deref().unwrap_or("-");
            let block = task.rex_block.as_deref().unwrap_or("-");
            let said = format!(
                "Dispatched `{}` -> {} / {} / {} ({})",
                task.id, task.project, window, block, task.title
            );
            println!("{}", label(&said));
            Ok(0)
        }
        Command::SessionResume { ids, all } => {
            const BY_ID: &str = "You can reopen a closed session from any client if it has a saved conversation.\nFind the ID with `vapor sessions`, then run `vapor sessions resume <session-id>`.";
            let client = VaporClient::from_env()?;
            // The daemon checks each named session on the resume request.
            let lost: Vec<_> = if !ids.is_empty() {
                Vec::new()
            } else {
                client
                    .list_tasks()
                    .await
                    .map_err(|err| format!("{err}\n{BY_ID}"))?
                    .into_iter()
                    .filter(|t| t.resumable_conversation().is_some())
                    .collect()
            };
            if ids.is_empty() && !all {
                if lost.is_empty() {
                    println!("No lost Claude sessions to resume.");
                } else {
                    println!("{}", session_table_header());
                    for task in &lost {
                        println!("{}", session_row(task));
                    }
                    println!(
                        "Run `vapor sessions resume --all` to reopen all the lost Claude sessions listed here."
                    );
                }
                println!("{BY_ID}");
                return Ok(0);
            }
            let targets: Vec<String> = if all {
                lost.iter().map(|t| t.id.clone()).collect()
            } else {
                ids
            };
            let mut failed = 0;
            // One at a time: each opens its pane before the next is asked for.
            for id in targets {
                match client.resume_task(&id).await {
                    Ok(task) => {
                        // A conversation ID can also name an existing Vapor session.
                        let new = (task.id != id).then(|| format!(" as `{}`", task.id));
                        let new = new.unwrap_or_default();
                        println!(
                            "{}",
                            label(&format!("Resumed `{id}`{new} ({})", task.title))
                        );
                        let known = task.facets.get(vapor_proto::NATIVE_SESSION_FACET);
                        let open = known.and_then(|known| known["id"].as_str());
                        if let Some(open) = open.filter(|open| *open != id)
                            && vapor_proto::is_conversation_id(&id)
                        {
                            println!(
                                "The conversation went on as `{}`, which has the newest message, so Vapor opened that one.",
                                terminal_safe(open)
                            );
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        eprintln!("vapor: {}", terminal_safe(&err));
                    }
                }
            }
            Ok(i32::from(failed > 0))
        }
        Command::Tasks => crate::shared::print_sessions(&VaporClient::from_env()?).await,
        Command::CodexDoctor { json } => Ok(crate::doctor::codex::run(json)),
        Command::Doctor { json } => {
            let report = collect_doctor_report().await;
            if json {
                let pretty = serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("failed to serialize doctor report: {e}"))?;
                println!("{pretty}");
            } else {
                print!("{}", format_doctor_report(&report));
            }
            Ok(0)
        }
        Command::AskClient {
            provider,
            extra_args,
        } => ask_client(provider, extra_args),
        Command::RunProvider {
            provider,
            mut extra_args,
        } => {
            let task_id = extract_task_flag(&mut extra_args)?;
            run_session_command(provider, task_id, extra_args, SessionLaunch::Provider).await
        }
        Command::NativeResumeWrapper { task_id } => {
            run_session_command(
                ProviderKind::Claude,
                Some(task_id),
                Vec::new(),
                SessionLaunch::NativeResume,
            )
            .await
        }
    }
}

/// Whether `vapor dispatch` starts the session in the shell's own folder: nothing names another
/// folder, a project, or another computer.
fn start_here(
    cwd: &Option<String>,
    project: &Option<String>,
    host: &Option<HostId>,
    prompt: &str,
) -> bool {
    let mentioned = vapor_core::dispatch::extract_at_project(prompt).0.is_some();
    cwd.is_none() && project.is_none() && host.is_none() && !mentioned
}

fn shell_folder() -> Option<String> {
    let folder = std::env::current_dir().ok()?;
    Some(folder.to_string_lossy().into_owned())
}

enum SessionLaunch {
    Provider,
    Spare,
    NativeResume,
    Rex(Box<vapor_providers::rex_recovery::Checkpoint>),
    /// The client runs already: an earlier release handed its session to this one.
    Handed(Box<crate::swap::handover::Handover>),
}

async fn run_session_command(
    provider: ProviderKind,
    task_id: Option<String>,
    extra_args: Vec<String>,
    launch: SessionLaunch,
) -> Result<i32, String> {
    // A session handed over across exec holds the person's terminal raw and in the
    // client's modes. Take both over before anything that can fail, so a failure below
    // still restores them.
    let _terminal = match &launch {
        SessionLaunch::Handed(handed) => Some(crate::host_tty::hold_handed(&handed.host)),
        _ => None,
    };
    // A handover retains an active process. A named task checks after
    // claiming its opening so only the winning pane reports a refusal.
    if task_id.is_none() && !matches!(&launch, SessionLaunch::Handed(_)) {
        vapor_providers::connections::allow_subscriptions()?;
    }
    let _release = crate::update_cli::hold_release();
    let client = match &launch {
        SessionLaunch::Rex(_) => VaporClient::local_from_env()?,
        // A client that runs already goes on without the pool's file, and without a daemon.
        SessionLaunch::Handed(_) => VaporClient::from_env()
            .or_else(|_| VaporClient::local_from_env())
            .unwrap_or_else(
                |_| VaporClient::standalone(crate::client::LocalPoolStore::in_memory()),
            ),
        _ => VaporClient::from_env()?,
    };
    let spawned = Arc::new(AtomicBool::new(false));
    let result = run_provider(
        client.clone(),
        provider,
        task_id.as_deref(),
        extra_args,
        Arc::clone(&spawned),
        launch,
    )
    .await;
    if result.is_err()
        && !spawned.load(Ordering::Relaxed)
        && let Some(id) = task_id.as_deref()
        && let Err(error) = client.task_launch_failed(id).await
    {
        eprintln!("vapor: could not report the launch failure: {error}");
    }
    result
}

const START_WAIT: Duration = Duration::from_secs(30);
const START_PAUSE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(500)
};

/// The record of the session that this wrapper runs. A daemon that is starting again answers
/// after a few seconds.
async fn own_record(client: &VaporClient, id: &str) -> Result<TaskRecord, String> {
    let record = client.get_task(id).await;
    if record.is_ok() {
        return record;
    }
    let (since, mut said) = (Instant::now(), false);
    while !matches!(client.health().await, Ok(true)) && since.elapsed() < START_WAIT {
        if !std::mem::replace(&mut said, true) {
            eprintln!("Waiting for the Vapor service.");
        }
        tokio::time::sleep(START_PAUSE).await;
    }
    client.get_task(id).await
}

/// Reads `vapor.mission.folder` for a worker handover when the older wrapper did not serialize it,
/// bounded so a slow or restarting daemon never stalls the terminal.
async fn handover_mission_folder(
    client: &VaporClient,
    task_id: &str,
    limit: Duration,
) -> Option<String> {
    let task = tokio::time::timeout(limit, client.get_task(task_id))
        .await
        .ok()?
        .ok()?;
    let (_, Role::Worker) = vapor_proto::missions::mission_of(&task)? else {
        return None;
    };
    vapor_proto::missions::mission_folder(&task).map(str::to_owned)
}

async fn run_provider(
    mut client: VaporClient,
    provider: ProviderKind,
    task_id: Option<&str>,
    mut extra_args: Vec<String>,
    spawned: Arc<AtomicBool>,
    launch: SessionLaunch,
) -> Result<i32, String> {
    let handle = tokio::runtime::Handle::current();
    let reopens = matches!(launch, SessionLaunch::NativeResume);
    let spare = matches!(launch, SessionLaunch::Spare);
    let (restore, mut handover) = match launch {
        SessionLaunch::Rex(item) => (Some(item), None),
        SessionLaunch::Handed(handed) => (None, Some(*handed)),
        SessionLaunch::Provider | SessionLaunch::NativeResume | SessionLaunch::Spare => {
            (None, None)
        }
    };
    let autopilot = extract_autopilot_flags(&mut extra_args, |name| env::var(name).ok())
        .or_else(|error| handover.is_some().then_some(Autopilot::OFF).ok_or(error))?;

    let cwd = match &handover {
        // The folder can be gone or renamed. The client's records keep the name it had.
        Some(handed) => handed.client.cwd.clone(),
        None => env::current_dir()
            .map_err(|e| format!("Resolve session directory: {e}"))?
            .to_string_lossy()
            .into_owned(),
    };
    let rex_env = RexEnv::detect();
    let carried = handover.as_mut().and_then(|h| h.opening.take());
    let provider = carried.as_ref().map_or(provider, |o| o.provider);
    let mut config = RunnerConfig::new(provider, cwd.clone());
    let mut native_resume = false;
    let mut mission = None;
    let mut kept = restore
        .as_ref()
        .map(|item| Saved::from(item.options.clone()));
    let mut recoverable = task_id.is_none();
    let mut receipt_fd = None;
    let mut attach_task_id = task_id.map(str::to_owned);
    config.pin_initial_provider = task_id.is_none();
    if let Some(opening) = carried {
        // The first wrapper already claimed this opening and delivered its prompt.
        attach_task_id = opening.task_id;
        receipt_fd = opening.receipt_fd;
        mission = opening.mission;
        recoverable = opening.recoverable;
        kept = opening.options;
        config.started = vapor_os::paths::local_client_home().zip(opening.started);
        config.knows_the_choice = opening.knows_the_choice;
        config.native_auto_review = opening.native_review;
        config.auto_followup = mission.is_none();
        config.worker = mission == Some(Role::Worker);
        config.mission_folder = opening.mission_folder;
        if config.worker
            && config.mission_folder.is_none()
            && let Some(tid) = attach_task_id.as_deref()
        {
            config.mission_folder =
                handover_mission_folder(&client, tid, Duration::from_millis(500)).await;
        }
        config.allow_cross_provider = opening.allow_cross_provider;
        config.resume = opening.resume;
    } else if let Some(tid) = task_id {
        use vapor_providers::mission_receipts;

        // An error goes to task_launch_failed. A duplicate pane must leave
        // the session that won the claim alone.
        let home = vapor_os::paths::local_client_home()
            .filter(|path| path.is_absolute())
            .ok_or("Set HOME to an absolute path before starting this session.")?;
        let opening = mission_receipts::opening(tid);
        let Some(receipt) = mission_receipts::hold(&home, tid, &opening, std::process::id())
            .map_err(|error| mission_receipts::start_error(&error))?
        else {
            eprintln!("This session was closed or is already running.");
            return Ok(1);
        };
        // The lock lives as long as this process, including across a release change.
        #[cfg(unix)]
        {
            receipt_fd = Some(std::os::fd::AsRawFd::as_raw_fd(&receipt));
        }
        std::mem::forget(receipt);
        let task = own_record(&client, tid).await?;
        if spare && !task.facets.contains_key(vapor_proto::missions::SPARE) {
            return Err("This worker no longer has a reservation.".into());
        }
        client.check_mission_lease(&task);
        check_project(&task)?;
        if task.uses_connection() {
            return Err("Open this connection from the Vapor screen.".into());
        }
        connection_session::check_unbound(&home, Some(provider), &extra_args)?;
        recoverable = !task.facets.contains_key("vapor.trigger");
        mission = follow_record(&mut config, &task);
        kept = crate::rex::recovery::kept_options(&task);
        config.take_choice(home, &task, kept.as_mut().map(|kept| &mut kept.options));
        if reopens && !task.resumes_native_conversation() {
            return Err("This task does not name a native Claude resume.".into());
        }
        match resume_from(&task)? {
            Some(_) if provider != task.provider => {
                return Err("A resume requires the client that held the conversation.".into());
            }
            Some(resume) => {
                config.resume = Some(resume);
                config.initial_prompt = task
                    .facets
                    .get(vapor_proto::RESUME_FACET)
                    .and_then(|resume| resume["prompt"].as_str())
                    .map(str::to_owned);
            }
            None => config.initial_prompt = Some(task.prompt),
        }
    } else if restore.is_none() && handover.is_none() {
        let shown = vapor_providers::model_cache::client(provider);
        config.first_login = crate::onboarding::logins::named_in_shell(&client, shown).await;
        if !reopens
            && config.first_login.is_none()
            && crate::rex::typed::fresh_subscription(shown, &extra_args)
        {
            config.started = subscription::start(&client, shown).await?;
        }
    }
    // The checkpoint has only what the last login made of the person's choice.
    if let Some(item) = &restore
        && let Some(home) = vapor_os::paths::local_client_home()
        && let Ok(tasks) = client.list_tasks().await
        && let Some(task) = tasks
            .iter()
            .find(|task| task.session_id.as_ref() == Some(&item.session))
        && vapor_proto::dispatch::Started::is_kept_up(task)
    {
        config.take_choice(home, task, kept.as_mut().map(|kept| &mut kept.options));
    }
    // A session opened to resume a native session resumes that one: arguments that name
    // or start another would leave it unclear which, so they are refused.
    if let Some(resume) = &config.resume
        && handover.is_none()
        && let Some(option) = names_a_session(config.provider, &extra_args)
    {
        return Err(format!(
            "This session resumes conversation {}, so its arguments cannot use `{option}`. \
             Remove it and start the session again.",
            resume.id
        ));
    }
    let host_id = vapor_os::paths::local_client_home()
        .and_then(|home| vapor_providers::host_identity::load_host_id(&home));
    // Older hosts used the ordinary wrapper for session-ID resumes. Claim
    // every validated resume with its original account and conversation.
    // An ordinary first registration would erase that ID before Claude starts.
    if let (Some(id), Some(resume)) = (task_id, &config.resume) {
        // A timed-out Rex launch cannot claim a retired task.
        let request = AttachTaskRequest {
            pid: std::process::id(),
            host_id: host_id.clone(),
            session_id: config.session_id.clone(),
            account_id: resume.account.clone(),
            rex_block: rex_env.block.clone(),
            native_session_id: None,
        };
        to_daemon::confirm_attachment(&client, id, request, &resume.id).await?;
        native_resume = true;
    }
    config.extra_args = extra_args;
    if let Some(handed) = &mut handover {
        // Re-register even when the client hasn't reported its conversation ID yet.
        spawned.store(true, Ordering::Relaxed);
        config.session_id = handed.session_id.clone();
        client.adopt_report_carry(std::mem::take(&mut handed.reports));
    }
    // Rex answers the provider's status-protocol query itself; elsewhere vapor does,
    // so the provider still reports working / blocked / idle.
    config.answer_status_query = !rex_env.is_inside_rex();
    config.auto_approve_folder = autopilot.approve_folder;
    config.auto_continue = autopilot.continue_turns;
    config.auto_followup &= autopilot.followup_turns;
    config.mission = mission.is_some();
    config.daemon_task = attach_task_id.is_some();
    config.primer = autopilot.primer;
    let auto_review_scope = if attach_task_id.is_some() {
        LaunchAutoReviewScope::Task {
            opted_out: !config.native_auto_review,
        }
    } else {
        LaunchAutoReviewScope::Interactive
    };
    config.native_auto_review = resolve_native_auto_review(
        auto_review_scope,
        autopilot.approvals.is_some(),
        config.approvals.mode,
    );
    let mut permissions = if let Some(saved) = &kept {
        config.left_out.clone_from(&saved.left_out);
        crate::rex::recovery::apply(&mut config, &saved.options)
    } else {
        crate::swap::settings::Permissions::default()
    };
    permissions.fixed = autopilot.approvals.or(permissions.fixed);
    let resume_work = if let Some(item) = &restore {
        crate::rex::recovery::claim(&client, &mut config, item).await?
    } else {
        false
    };

    // Start with all the launch restrictions, including those restored by Rex.
    let (permission_limit, problems) = config
        .follow_settings(
            permissions,
            mission.is_some(),
            vapor_os::paths::local_client_home(),
            |name| env::var(name).ok(),
        )
        .await?;
    let left_out = crate::rex::recovery::left_out_notice(&config);
    for problem in problems.iter().chain(&left_out) {
        if handover.is_none() {
            eprintln!("vapor: {problem}");
        }
    }

    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel::<ToDaemon>();
    let input = Arc::new(std::sync::Mutex::new(InputPoll::default()));
    let event_sender = spawn_session_task(
        &handle,
        to_daemon::tell(
            client.clone(),
            config.session_id.0.clone(),
            event_rx,
            Arc::clone(&input),
        ),
    );
    let limits = vapor_proto::session_approval::Limits {
        permissions: permission_mode(permission_limit),
        launch_questions: config.auto_approve_folder,
        transient_retries: config.auto_continue,
    };
    let inbox_recipient = Arc::new(crate::swap::InboxWatch::default());
    // Every restored terminal needs a fresh wrapper binding. Only an
    // interrupted turn waits for its confirmation before spawning.
    let (confirm, continuation) = if restore.is_some() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        (Some(tx), resume_work.then_some(rx))
    } else {
        (None, None)
    };
    let (approval_control, approval_watcher) = client
        .watch_session_approval(
            config.session_id.0.clone(),
            attach_task_id.clone(),
            limits,
            Arc::clone(&inbox_recipient),
            config.wants_approval_hook(),
            confirm,
        )
        .await;

    // Remote daemons do not accept inbox messages.
    let inbox = client.endpoint().is_some().then(|| {
        let idle = Arc::new(AtomicBool::new(false));
        let readiness = Arc::new(AtomicU8::new(
            vapor_proto::SessionDeliveryState::HumanActive.to_u8(),
        ));
        let supports_btw = Arc::new(AtomicBool::new(config.provider.supports_btw()));
        let (messages, held) = std::sync::mpsc::channel::<(u64, vapor_proto::InboxMessage)>();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let client = client.clone();
        let session = config.session_id.0.clone();
        let poll_idle = Arc::clone(&idle);
        let poll_readiness = Arc::clone(&readiness);
        let poll_btw = Arc::clone(&supports_btw);
        let recipient = Arc::clone(&inbox_recipient);
        let followups = config
            .settings
            .as_ref()
            .filter(|_| config.auto_continue && config.auto_followup)
            .map(|(reader, _)| reader.clone());
        let instance = approval_control.instance().map(str::to_owned);
        let fetch = move |poll| {
            let (client, session) = (client.clone(), session.clone());
            let state =
                vapor_proto::SessionDeliveryState::from_u8(poll_readiness.load(Ordering::Relaxed));
            let btw = poll_btw.load(Ordering::Relaxed);
            let idle_now = poll_idle.load(Ordering::Relaxed);
            let receiver = Arc::clone(&recipient);
            // Stamp the entire poll, including the recipient snapshot.
            // A reset racing this poll cannot relabel an old claim.
            let claim_epoch = receiver.current_reset_epoch();
            let seen = receiver.snapshot();
            let followups = followups.clone();
            let input = Arc::clone(&input);
            let instance = instance.clone();
            async move {
                if let Some(epoch) = receiver.pending_reset() {
                    let outcome = client.reset_session_inbox(&session).await?;
                    receiver.complete_reset(epoch, outcome);
                    return Ok(None);
                }
                if !idle_now || receiver.current_reset_epoch() != claim_epoch {
                    return Ok(None);
                }
                if let (Some(instance), Some(binding)) = (instance, seen.binding.clone()) {
                    let Some(poll) = input.lock().unwrap_or_else(|e| e.into_inner()).next() else {
                        return Ok(None);
                    };
                    let claim = vapor_proto::session_input::ReceiveInput {
                        steer_turn: None,
                        poll,
                        prompt_revision: seen.revision,
                        session_id: session.clone(),
                        instance,
                        binding,
                        idle: seen.idle && state == vapor_proto::SessionDeliveryState::IdlePrompt,
                    };
                    let current = || {
                        receiver.current_reset_epoch() == claim_epoch
                            && receiver.steering_current(&seen)
                    };
                    if let Some(m) = client
                        .receive_input(claim, seen.steering.as_ref(), current)
                        .await
                    {
                        if receiver.current_reset_epoch() == claim_epoch
                            && receiver.accept_claim(&seen, &m.id)
                        {
                            input.lock().unwrap_or_else(|e| e.into_inner()).pending =
                                Some(m.id.clone());
                            return Ok(Some((claim_epoch, m)));
                        }
                        let _ = client
                            .settle_inbox(&session, &m.id, crate::autopilot::INBOX_REFUSED)
                            .await;
                        return Ok(None);
                    }
                }
                if poll == InboxPoll::BackoffHint
                    || state == vapor_proto::SessionDeliveryState::HumanActive
                {
                    return Ok(None);
                }
                let ordinary = receiver
                    .claim_notice(
                        &client,
                        &session,
                        claim_epoch,
                        state,
                        btw,
                        followups.is_some() && seen.idle && state == vapor_proto::SessionDeliveryState::IdlePrompt,
                    )
                    .await?;
                let Some(mut m) = ordinary else {
                    return Ok(None);
                };
                if m.id.starts_with(vapor_proto::selection_effects::INBOX_REF)
                    || m.id.starts_with(vapor_proto::session_input::INBOX_REF)
                {
                    return Ok(None);
                }
                m.selection_binding = None;
                // [sessions.open] A person can change follow-ups or start
                // another turn while the host checks the merge. Keep the news.
                if let Some(news) = crate::autopilot::merge_news(&m) {
                    let allowed = if let Some(reader) = followups {
                        matches!(
                            tokio::time::timeout(std::time::Duration::from_secs(1), reader.request()).await,
                            Ok(Ok((current, _))) if current.followup_turns
                        )
                    } else {
                        false
                    };
                    if !allowed || receiver.snapshot() != seen {
                        m.text.truncate(news.len());
                    }
                }
                if receiver.current_reset_epoch() != claim_epoch {
                    let stale = crate::autopilot::INBOX_STALE;
                    let _ = client.settle_inbox(&session, &m.id, stale).await;
                    return Ok(None);
                }
                Ok(Some((claim_epoch, m)))
            }
        };
        // A message that arrives as the session ends has nobody to type it.
        let lost_tx = event_tx.clone();
        let lost = move |id: String| {
            let outcome = crate::autopilot::untyped_on_exit(&id);
            let _ = lost_tx.send(ToDaemon::InboxSettled(id, outcome));
        };
        let reset_watch = Arc::clone(&inbox_recipient);
        let poller = spawn_session_task(
            &handle,
            poll_inbox_with_reset(
                fetch,
                Arc::clone(&idle),
                move || reset_watch.pending_reset().is_some(),
                inbox_recipient.wake.clone(),
                messages,
                stopped,
                lost,
            ),
        );
        (
            poller,
            stop,
            held,
            idle,
            readiness,
            supports_btw,
            event_tx.clone(),
        )
    });
    let (inbox_poller, inbox_link) = match inbox {
        Some((poller, stop, held, idle, readiness, supports_btw, settle_tx)) => (
            Some((poller, stop)),
            Some((held, idle, readiness, supports_btw, settle_tx)),
        ),
        None => (None, None),
    };
    let register_tx = event_tx.clone();
    let sight_tx = event_tx.clone();
    let answer_tx = event_tx.clone();
    let finished_tx = event_tx.clone();
    // Says which installation this process runs on, so only a daemon on the same
    // machine watches its pid.
    let reset_client = client.clone();
    let reset_handle = handle.clone();
    let network_client = client.clone();
    let network_handle = handle.clone();
    let (open_client, open_handle) = (client.clone(), handle.clone());
    let this_host = host_id.clone();
    let probe_client = client.clone();
    let probe_handle = handle.clone();
    let probe_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let probe_task_cb = Arc::clone(&probe_task);
    let token_client = client.clone();
    let token_session = config.session_id.0.clone();

    let local_access = client
        .session_access_endpoint()
        .filter(|_| std::env::var_os(crate::swap::SESSION_ID_ENV).is_none())
        .cloned();
    let saved = crate::rex::recovery::for_registration(&config);
    let left_out = config.left_out.clone();
    let original = config.provider;
    let (paid_send, paid_ready) = std::sync::mpsc::channel();
    let outcome = tokio::task::spawn_blocking(move || {
        use vapor_providers::session_options::{Choices, WithOptions};
        let register_id = attach_task_id.clone();
        let in_rex = rex_env.block.is_some();
        let register = move |pid,
                             session_id: &vapor_proto::SessionId,
                             account_id: &AccountId,
                             provider: ProviderKind,
                             native: Option<&str>,
                             runs: crate::swap::Runs| {
            let options = crate::rex::recovery::launched_options(&saved, original, provider, &runs);
            let choices = Choices {
                options: Some(Box::new(options)),
                left_out: left_out.clone(),
                choice: runs.choice,
                connection: None,
            };
            let registration = if let Some(tid) = &register_id {
                Registration::Attach(
                    tid.clone(),
                    WithOptions {
                        choices,
                        request: vapor_proto::dispatch::Attachment {
                            launch: runs.launch,
                            request: AttachTaskRequest {
                                pid,
                                host_id: host_id.clone(),
                                session_id: session_id.clone(),
                                account_id: account_id.clone(),
                                rex_block: rex_env.block.clone(),
                                native_session_id: native.map(str::to_owned),
                            },
                        },
                    },
                )
            } else {
                Registration::Adopt(WithOptions {
                    choices,
                    request: AdoptSessionRequest {
                        native_session_id: native.map(str::to_owned),
                        pid,
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        account_id: account_id.clone(),
                        provider,
                        cwd: cwd.clone(),
                        rex_session: rex_env.session.clone(),
                        rex_block: rex_env.block.clone(),
                    },
                })
            };
            let _ = register_tx.send(ToDaemon::Register(registration));
        };
        let first = register.clone();
        let reopening = restore.as_ref().map(|item| item.conversation.clone());
        let moves = follows_releases(mission, env::var_os(crate::swap::SESSION_ID_ENV).is_some());
        let opening = (attach_task_id.is_some() || kept.is_some()).then(|| Opening {
            provider,
            task_id: attach_task_id,
            receipt_fd,
            started: config.started.as_ref().map(|(_, choice)| choice.clone()),
            knows_the_choice: config.knows_the_choice,
            resume: config.resume.clone(),
            allow_cross_provider: config.allow_cross_provider,
            options: kept,
            native_review: config.native_auto_review,
            mission,
            mission_folder: config.mission_folder.clone(),
            recoverable,
        });
        let carry_client = client.clone();
        let turns = config.handoff_dir.with_file_name("next-client.lock");
        let capture = mission.is_none() && local_access.is_some();
        let can_finish = capture
            && opening.is_some()
            && !native_resume
            && restore.is_none()
            && config.resume.is_none()
            && in_rex;
        let mut runner = PtySessionRunner::new(config, client)
            .with_turns(turns)
            .with_handover(handover)
            .with_rex_recovery(recoverable, restore, continuation)
            .with_session_approval(approval_control)
            .with_network_check(move || {
                let client = network_client.clone();
                let (tx, rx) = std::sync::mpsc::channel();
                spawn_session_task(&network_handle, async move {
                    let _ = tx.send(crate::presence_cli::codex(&client).await);
                });
                rx
            })
            .with_report_callback(move |event, progress| {
                // Before the first child starts, allow the host time to enroll
                // this wrapper, including a report retry. During rotation only
                // wait briefly for the host to check the live lease.
                if let vapor_proto::PoolEvent::SessionStarted {
                    session_id,
                    account_id,
                    provider,
                    ..
                } = &event
                    && !native_resume
                {
                    // File the start under the same record as later events.
                    // A native resume already claimed its record before leasing.
                    // A concurrent manual resume must see the Rex owner for
                    // the whole interval between its claim and child spawn.
                    first(
                        std::process::id(),
                        session_id,
                        account_id,
                        *provider,
                        reopening.as_deref(),
                        crate::swap::Runs::pending(*provider),
                    );
                }
                let wait = match event {
                    vapor_proto::PoolEvent::SessionStarted { .. } => {
                        std::time::Duration::from_secs(3)
                    }
                    vapor_proto::PoolEvent::LimitHit {
                        resolved_by_reset: false,
                        ..
                    } => std::time::Duration::from_millis(100),
                    _ => {
                        let _ = event_tx.send(ToDaemon::report(event, progress));
                        return;
                    }
                };
                let (sent, received) = std::sync::mpsc::sync_channel(1);
                if event_tx
                    .send(ToDaemon::Event(Box::new(event), Some(sent), progress))
                    .is_ok()
                {
                    let _ = received.recv_timeout(wait);
                }
            })
            .with_sight_callback(move |sight| {
                let _ = sight_tx.send(ToDaemon::Sight(sight));
            })
            .with_claim_reset_callback(move |account| {
                reset_handle
                    .block_on(reset_client.claim_reset(&account.id))
                    .ok()
            })
            // Without an answer in time, the conversation opens as the person asked.
            .with_open_conversations(move |id| {
                let tasks = open_client.list_tasks();
                let tasks = async { tokio::time::timeout(Duration::from_secs(2), tasks).await };
                let tasks = open_handle.block_on(tasks).ok().and_then(Result::ok);
                let mut tasks = tasks.iter().flatten();
                let open = tasks.find(|task| has_open(task, this_host.as_ref(), id));
                open.map(|task| task.title.clone())
            })
            .with_claude_signed_out_callback(move |_account_id| {
                let mut slot = probe_task_cb.lock().unwrap_or_else(|e| e.into_inner());
                if slot
                    .as_ref()
                    .is_none_or(tokio::task::JoinHandle::is_finished)
                {
                    let client = probe_client.clone();
                    *slot = Some(spawn_session_task(&probe_handle, async move {
                        let _ = client.probe().await;
                    }));
                }
            })
            .with_local_session_access(local_access)
            .with_session_token_source({
                let session = token_session.clone();
                move || token_client.session_token_for(&session)
            });
        if can_finish {
            runner = runner.on_finished_answer(move |session, answer| {
                let _ = finished_tx.send(ToDaemon::finished(session, answer));
            });
        }
        if capture {
            if moves && recoverable {
                runner = runner.with_paid_fallback(paid_send, paid_fallback::prepare);
            }
            runner = runner.on_followup_answer(move |session, answer| {
                let _ = answer_tx.send(ToDaemon::Followups(session, answer));
            });
        }
        if let Some((held, idle, readiness, supports_btw, settle_tx)) = inbox_link {
            runner = runner
                .with_inbox_readiness(
                    held,
                    move |id, outcome| {
                        let _ = settle_tx.send(ToDaemon::InboxSettled(id, outcome));
                    },
                    idle,
                    readiness,
                    supports_btw,
                )
                .with_inbox_recipient(inbox_recipient);
        }
        if moves {
            runner = runner.with_release_handover(Box::new(move || {
                (carry_client.report_carry(), opening.clone())
            }));
        }
        runner = runner.with_launch_callback(
            move |pid, session_id, account_id, provider, native, runs| {
                // Replace the provisional registration when the launch adds
                // a conversation, model, or known login policy. [sessions.open]
                let first = !spawned.swap(true, Ordering::Relaxed);
                if !first || native.is_some() || runs != crate::swap::Runs::pending(provider) {
                    register(pid, session_id, account_id, provider, native, runs);
                }
            },
        );
        runner.run_interactive()
    })
    .await
    .map_err(|e| format!("session runner task panicked: {e}"))
    .and_then(|result| result);
    let pending_probe = probe_task.lock().unwrap_or_else(|e| e.into_inner()).take();
    if outcome.is_err()
        && let Some(task) = pending_probe
    {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(250), task).await;
    }
    if let Some(watcher) = approval_watcher {
        watcher.abort();
        let _ = watcher.await;
    }
    // The runner is gone. A request already on its way to the daemon may still come
    // back with a message, which the poller then reports as not typed.
    if let Some((mut poller, stop)) = inbox_poller {
        drop(stop);
        if tokio::time::timeout(std::time::Duration::from_secs(3), &mut poller)
            .await
            .is_err()
        {
            poller.abort();
            let _ = poller.await;
        }
    }

    // Let pending lifecycle events reach the daemon even when the runner exits with an error.
    to_daemon::finish(event_sender).await;
    let code = outcome?.exit_code;
    match paid_ready.try_recv() {
        Ok(ready) => ready.run().await,
        Err(_) => Ok(code),
    }
}

/// A mission's chat stays open for the person. Workers and nested commands end on their own.
fn follows_releases(mission: Option<Role>, nested: bool) -> bool {
    !nested && mission != Some(Role::Worker)
}

/// Whether this session has the conversation open. A record can outlive its process.
fn has_open(task: &vapor_proto::TaskRecord, host: Option<&vapor_proto::HostId>, id: &str) -> bool {
    use vapor_proto::TaskState::{Exited, Failed};
    let known = task.facets.get(vapor_proto::NATIVE_SESSION_FACET);
    known.is_some_and(|known| known["id"] == id)
        && !matches!(task.state, Exited | Failed)
        && task.host_id.as_ref().is_none_or(|its| Some(its) == host)
        && task.pid.and_then(vapor_os::process::is_alive) == Some(true)
}

fn permission_mode(
    mode: crate::approvals::ApprovalMode,
) -> vapor_proto::session_approval::PermissionMode {
    use crate::approvals::ApprovalMode;
    use vapor_proto::session_approval::PermissionMode;
    match mode {
        ApprovalMode::Auto => PermissionMode::Auto,
        ApprovalMode::Review => PermissionMode::Review,
        ApprovalMode::Off => PermissionMode::Off,
    }
}

fn check_project(task: &TaskRecord) -> Result<(), String> {
    if task
        .facets
        .contains_key(vapor_proto::home::PROJECT_IDENTITY)
        && !env::current_dir()
            .ok()
            .and_then(|path| path.into_os_string().into_string().ok())
            .is_some_and(|cwd| same_project(&cwd, task))
    {
        return Err(
            "The project changed before the session opened. Choose a folder and try again.".into(),
        );
    }
    Ok(())
}

// [prompt.start] Rex can open a pane after the original checkout was replaced.
fn same_project(cwd: &str, task: &vapor_proto::TaskRecord) -> bool {
    let Some(identity) = task.facets.get(vapor_proto::home::PROJECT_IDENTITY) else {
        return true;
    };
    cwd == task.cwd
        && vapor_os::paths::checkout_identity(std::path::Path::new(cwd))
            .is_some_and(|actual| Some(actual.as_str()) == identity.as_str())
}

/// What a session's record says about how Vapor runs it.
fn follow_record(config: &mut RunnerConfig, task: &vapor_proto::TaskRecord) -> Option<Role> {
    let says = |facet: &str, value: bool| {
        let said = task.facets.get(facet).and_then(serde_json::Value::as_bool);
        said == Some(value)
    };
    config.pin_initial_provider = says("vapor.initial_provider", true);
    let login = task.facets.get(vapor_proto::FIRST_LOGIN);
    config.first_login = login.and_then(|id| Some(AccountId(id.as_str()?.to_owned())));
    config.native_auto_review = !says("vapor.native_auto_review", false);
    // The manager of a mission says what its sessions do next. A follow-up from somebody else
    // would come between.
    let mission = vapor_proto::missions::mission_of(task).map(|(_, role)| role);
    config.auto_followup = mission.is_none();
    config.worker = mission == Some(Role::Worker);
    config.mission_folder = config
        .worker
        .then(|| vapor_proto::missions::mission_folder(task).map(str::to_owned))
        .flatten();
    mission
}

/// The conversation a session record launched to resume another names, when it is one.
/// Its `prompt`, when it has one, goes to the client after the resume.
/// A record meant to resume that names none usable is refused rather than started on its
/// placeholder prompt.
fn resume_from(
    task: &vapor_proto::TaskRecord,
) -> Result<Option<crate::swap::ResumeConversation>, String> {
    let Some(facet) = task.facets.get(vapor_proto::RESUME_FACET) else {
        return Ok(None);
    };
    let id = facet.get("id").and_then(|v| v.as_str());
    let account = facet.get("account_id").and_then(|v| v.as_str());
    match (id, account) {
        (Some(id), Some(account)) if vapor_proto::is_conversation_id(id) => {
            Ok(Some(crate::swap::ResumeConversation {
                id: id.to_owned(),
                account: vapor_proto::AccountId(account.to_owned()),
            }))
        }
        _ => Err(format!(
            "Session `{}` was opened to resume a conversation it does not name",
            task.id
        )),
    }
}

/// The first option before `--` in a client command line that resumes, continues, forks, or
/// names a native session.
fn names_a_session(provider: ProviderKind, args: &[String]) -> Option<&str> {
    args.iter()
        .take_while(|a| *a != "--")
        .map(|a| a.split_once('=').map_or(a.as_str(), |(name, _)| name))
        .find(|a| {
            matches!(
                *a,
                "--resume" | "-r" | "--continue" | "-c" | "--fork-session" | "--session-id"
            ) || (provider == ProviderKind::Grok && *a == "-s")
        })
}

/// How often an idle session asks the daemon for a message.
const INBOX_POLL: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest wait between two asks of a daemon that keeps failing.
const INBOX_POLL_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// The wait before the next ask, after `failures` asks in a row failed: a daemon that is
/// down, or too old to have an inbox, is asked less and less often.
fn inbox_poll_delay(failures: u32) -> std::time::Duration {
    INBOX_POLL
        .saturating_mul(1 << failures.min(4))
        .min(INBOX_POLL_MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchAutoReviewScope {
    Interactive,
    Task { opted_out: bool },
}

/// Whether a launch enables the provider's native automatic permission review flags.
///
/// Tasks that explicitly opted out via `vapor.native_auto_review = false` stay off unless
/// the caller overrides `--approvals`.
fn resolve_native_auto_review(
    scope: LaunchAutoReviewScope,
    approvals_override: bool,
    mode: crate::approvals::ApprovalMode,
) -> bool {
    let permitted = match scope {
        LaunchAutoReviewScope::Interactive => true,
        LaunchAutoReviewScope::Task { opted_out } => !opted_out || approvals_override,
    };
    permitted && mode == crate::approvals::ApprovalMode::Auto
}

/// One serial poller owns the terminal. Its next poll proves that the
/// previous response, even if lost, cannot lead to any more keystrokes.
/// Losing the receipt keeps the result unknown without blocking the queue.
#[derive(Default)]
struct InputPoll {
    sequence: u64,
    pending: Option<String>,
}

impl InputPoll {
    fn next(&mut self) -> Option<u64> {
        if self.pending.is_some() {
            return None;
        }
        self.sequence = self.sequence.checked_add(1)?;
        Some(self.sequence)
    }

    fn finished(&mut self, id: &str) {
        if self.pending.as_deref() == Some(id) {
            self.pending = None;
        }
    }
}

trait InboxPayload {
    fn into_id(self) -> String;
}

impl InboxPayload for vapor_proto::InboxMessage {
    fn into_id(self) -> String {
        self.id
    }
}

impl InboxPayload for (u64, vapor_proto::InboxMessage) {
    fn into_id(self) -> String {
        self.1.id
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InboxPoll {
    Timer,
    Hint,
    /// Person input can wake its own channel while the ordinary inbox backs off.
    BackoffHint,
}

/// Hands the messages `fetch` gets from the daemon to the session's runner, asking only
/// while `idle` is set. Failures are silent: the session runs the same without an inbox.
///
/// It ends when `stop` is dropped or the runner is gone. A message it gets after the
/// runner is gone goes to `lost`, by id.
#[cfg(test)]
async fn poll_inbox<F, Fut>(
    fetch: F,
    idle: Arc<AtomicBool>,
    wake: Arc<tokio::sync::Notify>,
    messages: std::sync::mpsc::Sender<vapor_proto::InboxMessage>,
    stop: tokio::sync::oneshot::Receiver<()>,
    lost: impl Fn(String),
) where
    F: FnMut(InboxPoll) -> Fut,
    Fut: Future<Output = Result<Option<vapor_proto::InboxMessage>, String>>,
{
    poll_inbox_with_reset(fetch, idle, || false, wake, messages, stop, lost).await;
}

/// Like [`poll_inbox`], and also invokes `fetch` when `pending_reset` reports an
/// in-place conversation reset so stale messages are retired even while the session
/// is busy.
async fn poll_inbox_with_reset<M, F, Fut>(
    mut fetch: F,
    idle: Arc<AtomicBool>,
    pending_reset: impl Fn() -> bool,
    wake: Arc<tokio::sync::Notify>,
    messages: std::sync::mpsc::Sender<M>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    lost: impl Fn(String),
) where
    M: InboxPayload,
    F: FnMut(InboxPoll) -> Fut,
    Fut: Future<Output = Result<Option<M>, String>>,
{
    use tokio::time::{Duration, Instant, sleep_until};
    let mut failures = 0u32;
    let mut earliest = Instant::now();
    let mut next = earliest + INBOX_POLL;
    loop {
        // Coalesce hints and keep them separate from the legacy inbox's polling
        // and backoff schedule. The timer covers an interrupted long poll.
        let signalled = tokio::select! {
            biased;
            _ = &mut stop => return,
            () = sleep_until(next) => false,
            () = async {
                if Instant::now() < earliest {
                    sleep_until(earliest).await;
                }
                wake.notified().await;
            } => true,
        };
        if idle.load(Ordering::Relaxed) || pending_reset() {
            let poll = if !signalled {
                InboxPoll::Timer
            } else if failures > 0 {
                InboxPoll::BackoffHint
            } else {
                InboxPoll::Hint
            };
            let result = fetch(poll).await;
            earliest = Instant::now() + Duration::from_millis(250);
            if !signalled {
                failures = if result.is_err() {
                    failures.saturating_add(1)
                } else {
                    0
                };
            }
            if let Ok(Some(message)) = result
                && let Err(std::sync::mpsc::SendError(message)) = messages.send(message)
            {
                lost(message.into_id());
                return;
            }
        }
        if !signalled {
            next = Instant::now() + inbox_poll_delay(failures);
        }
    }
}

/// Column names of `vapor harness ls`.
fn harness_table_header() -> String {
    format!(
        "{:<24} {:<12} {:<20} {:<10} {:<8} CONFIG_DIR",
        "ID", "PROVIDER", "LABEL", "STATE", "SESSIONS"
    )
}

fn uses_shared_sign_in(account: &AccountRecord) -> bool {
    vapor_proto::home::AntigravityLogin::from_record(account)
        .is_some_and(|login| login.slot == Some(vapor_proto::ExclusiveSlotState::Active))
}

fn harness_state(account: &AccountRecord) -> &'static str {
    if vapor_providers::interrupted::hold_reason(account.provider, &account.readiness).is_some() {
        return "blocked";
    }
    // Enrollment verifies a login. Its first allowance may still be pending. [usage.login]
    if account.provider == ProviderKind::Grok
        && account.readiness == AccountReadiness::Ready
        && account
            .usage
            .as_ref()
            .and_then(|usage| usage.weekly.as_ref())
            .is_none()
    {
        return "unverified";
    }
    crate::shared::login_blocker(account).unwrap_or_else(|| format_readiness(&account.readiness))
}

fn antigravity_notes(account: &AccountRecord) -> impl Iterator<Item = &'static str> {
    [
        account.has_agy_profile().then_some("private"),
        account.agy_default().then_some("default"),
    ]
    .into_iter()
    .flatten()
}

fn harness_notes(account: &AccountRecord, now: u64) -> String {
    let mut notes: Vec<_> = antigravity_notes(account).map(str::to_owned).collect();
    if let Some(email) = account.login_email() {
        notes.extend(account.login_plan().map(str::to_owned));
        let label = account.label.trim();
        if !label.is_empty()
            && !label
                .strip_suffix(" (local)")
                .unwrap_or(label)
                .eq_ignore_ascii_case(email)
        {
            notes.push(format!("label {label}"));
        }
        let peers: Vec<_> = account.same_login_as().collect();
        if !peers.is_empty() {
            notes.push(format!("same login as {}", peers.join(", ")));
        }
    }
    if account.is_separate() {
        notes.push("separate".into());
    }
    if vapor_core::ranking::operator_hold(&account.readiness) {
        notes.push("choose Resume in Usage".into());
    }
    notes.extend(sign_in_note(account, now));
    if notes.is_empty() {
        String::new()
    } else {
        format!("  ({})", notes.join(" · "))
    }
}

fn imported_line(stored: &AccountRecord) -> String {
    label(&format!(
        "Imported `{}` ({}) -> {}",
        stored.id.0,
        stored.provider.as_str(),
        stored.config_dir.as_deref().unwrap_or("-")
    ))
}

fn import_outcome(row: &vapor_proto::ImportInventoryRow) -> &'static str {
    use vapor_proto::ImportStatus;
    match row.status {
        ImportStatus::Imported => "Added to the pool",
        ImportStatus::Existing => "Already in the pool",
        ImportStatus::Alias => "Shares a provider login with a harness already in the pool",
        ImportStatus::Unavailable => "Check the local sign-in, then sync again",
    }
}

fn format_readiness(readiness: &AccountReadiness) -> &'static str {
    match readiness {
        AccountReadiness::Ready => "ready",
        AccountReadiness::Held { .. } => "paused",
        AccountReadiness::Limited { .. } if vapor_core::ranking::timed_hold(readiness) => "paused",
        AccountReadiness::Limited { .. } => "limited",
        AccountReadiness::SignedOut => "signed_out",
    }
}

/// A harness can have running sessions even after it stops accepting new ones.
fn sign_in_note(account: &AccountRecord, now: u64) -> Option<String> {
    use vapor_providers::claude_login::{SHOW_WITHIN_SECS, remaining};
    if account.active_sessions > 0 && account.readiness == AccountReadiness::SignedOut {
        return Some(
            "Leave active sessions running during cleanup. Check `vapor sessions`.".into(),
        );
    }
    let at = account.facets.get("vapor-claude-login")?["expires_at_secs"].as_u64()?;
    if at > now.saturating_add(SHOW_WITHIN_SECS) {
        return None;
    }
    Some(match remaining(at, now).as_str() {
        "expired" => "sign-in expired".into(),
        left => format!("sign-in expires in {left}"),
    })
}

fn format_claim_reset_status(status: ClaimResetStatus) -> &'static str {
    match status {
        ClaimResetStatus::Restored => "restored",
        ClaimResetStatus::Submitted => "submitted",
        ClaimResetStatus::NotClaimed => "not_claimed",
        ClaimResetStatus::NotOffered => "not_offered",
        ClaimResetStatus::Unavailable => "unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    // [sessions.by-hand]
    #[test]
    fn help_for_a_named_connection_never_enters_the_subscription_launcher() {
        for client in ["codex", "claude", "agy"] {
            for flag in ["--help", "-h"] {
                for args in [
                    vec_s(&[client, "--connection", "work", flag]),
                    vec_s(&[client, flag, "--connection=work"]),
                ] {
                    let parsed = parse_args(args.clone());
                    assert!(only_a_text(&args, &parsed));
                    assert_eq!(parsed.unwrap(), Command::Connections(vec_s(&["--help"])));
                }
                assert!(matches!(
                    parse_args(vec_s(&[client, flag])),
                    Ok(Command::AskClient { .. })
                ));
            }
            let args = vec_s(&[client, "--connection=work", "--", "--help"]);
            assert!(!only_a_text(&args, &parse_args(args.clone())));
        }
    }

    #[test]
    fn unavailable_commands_point_to_the_command_list() {
        for name in ["links", "panel", "host"] {
            let said = parse_args(vec_s(&[name])).unwrap_err();
            assert!(
                said.contains(name) && said.contains("vapor --help"),
                "{said}"
            );
            assert!(
                !said.contains("left Vapor") && !said.contains("0.8"),
                "{said}"
            );
        }
        let said = parse_args(vec_s(&["login"])).unwrap_err();
        assert!(said.contains("vapor harness login"), "{said}");
    }

    #[test]
    fn arguments_that_name_another_session_are_found_in_any_spelling() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let id = "0f8e6c1a-1111-4222-8333-444455556666";
        for (line, option) in [
            (args(&["--resume", id]), "--resume"),
            (args(&["--model", "opus", "-r", id]), "-r"),
            (args(&[&format!("--resume={id}")]), "--resume"),
            (args(&["--continue"]), "--continue"),
            (args(&["-c"]), "-c"),
            (args(&["--fork-session"]), "--fork-session"),
            (args(&[&format!("--session-id={id}")]), "--session-id"),
            (args(&["-s", id]), "-s"),
        ] {
            assert_eq!(
                names_a_session(ProviderKind::Grok, &line),
                Some(option),
                "{line:?}"
            );
        }
        for line in [
            args(&[]),
            args(&["--model", "opus"]),
            args(&["--", "--resume", id]),
            args(&["--resume-later"]),
        ] {
            assert_eq!(
                names_a_session(ProviderKind::Claude, &line),
                None,
                "{line:?}"
            );
        }
    }

    #[test]
    fn only_the_manager_follows_up_on_a_missions_sessions() {
        use vapor_proto::home::Role;
        use vapor_proto::missions::{FACET, facet};
        let mut task: vapor_proto::TaskRecord = serde_json::from_value(serde_json::json!({
            "id": "t", "title": "t", "prompt": "p", "cwd": "/w", "provider": "claude",
            "project": "w", "rex_session": "w", "headline": "",
            "state": "launching", "created_at_secs": 1, "updated_at_secs": 1,
        }))
        .unwrap();
        let behavior = |task: &vapor_proto::TaskRecord| {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/w");
            let mission = follow_record(&mut config, task);
            assert!(!follows_releases(mission, true));
            assert_eq!(config.worker, mission == Some(Role::Worker));
            (config.auto_followup, follows_releases(mission, false))
        };
        assert_eq!(behavior(&task), (true, true));
        task.facets.insert(FACET.into(), facet("m-1", Role::Chat));
        assert_eq!(behavior(&task), (false, true));
        task.facets.insert(FACET.into(), facet("m-1", Role::Worker));
        assert_eq!(behavior(&task), (false, false));

        // Only a worker record carries the mission's folder for worktree trust.
        task.facets.insert(
            FACET.into(),
            vapor_proto::missions::facet_in("m-1", Role::Worker, Some("/src/app")),
        );
        let mut worker = RunnerConfig::new(ProviderKind::Codex, "/state/worktrees/m-1/app-m-1-w1");
        follow_record(&mut worker, &task);
        assert_eq!(worker.mission_folder.as_deref(), Some("/src/app"));

        task.facets.insert(
            FACET.into(),
            vapor_proto::missions::facet_in("m-1", Role::Chat, Some("/src/app")),
        );
        let mut chat = RunnerConfig::new(ProviderKind::Codex, "/src/app");
        follow_record(&mut chat, &task);
        assert_eq!(chat.mission_folder, None);
    }

    #[tokio::test]
    async fn handover_mission_folder_reads_worker_folder_and_bounds_stalls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let worker_body = serde_json::json!({
                "id": "w1", "title": "w1", "prompt": "p", "cwd": "/trees/w1", "provider": "codex",
                "project": "w1", "rex_session": "m", "headline": "", "state": "launching",
                "created_at_secs": 1, "updated_at_secs": 1,
                "facets": {
                    vapor_proto::missions::FACET:
                        vapor_proto::missions::facet_in("m-1", Role::Worker, Some("/src/app"))
                },
            })
            .to_string();
            let chat_body = serde_json::json!({
                "id": "c1", "title": "c1", "prompt": "p", "cwd": "/src/app", "provider": "codex",
                "project": "c1", "rex_session": "m", "headline": "", "state": "launching",
                "created_at_secs": 1, "updated_at_secs": 1,
                "facets": {
                    vapor_proto::missions::FACET:
                        vapor_proto::missions::facet_in("m-1", Role::Chat, Some("/src/app"))
                },
            })
            .to_string();
            for body in [Some(worker_body), Some(chat_body), None] {
                let Ok(Ok((mut stream, _))) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
                else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                if let Some(body) = body {
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                } else {
                    // Hold open without replying to exercise the timeout bound.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        });

        let client = VaporClient::new(&format!("http://{addr}"), None).unwrap();
        assert_eq!(
            handover_mission_folder(&client, "w1", Duration::from_secs(1))
                .await
                .as_deref(),
            Some("/src/app")
        );
        assert_eq!(
            handover_mission_folder(&client, "c1", Duration::from_secs(1)).await,
            None
        );
        assert_eq!(
            handover_mission_folder(&client, "slow", Duration::from_millis(50)).await,
            None
        );
        server.abort();
    }

    #[test]
    fn an_automatic_project_cannot_be_replaced_while_rex_opens() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cwd = root.to_str().unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        let Some(identity) = vapor_os::paths::checkout_identity(&root) else {
            return;
        };
        let task: vapor_proto::TaskRecord = serde_json::from_value(serde_json::json!({
            "id":"t", "title":"t", "prompt":"p", "cwd":cwd, "provider":"claude",
            "project":"w","rex_session":"w","headline":"","state":"launching",
            "created_at_secs":1,"updated_at_secs":1,
            "facets":{vapor_proto::home::PROJECT_IDENTITY:identity}
        }))
        .unwrap();
        assert!(same_project(cwd, &task));
        assert!(!same_project("/", &task));
        std::fs::rename(root.join(".git"), root.join("old")).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        assert!(!same_project(cwd, &task));
    }

    #[test]
    fn a_record_can_name_the_login_that_its_session_starts_on() {
        let first = |facets: serde_json::Value| {
            let task: vapor_proto::TaskRecord = serde_json::from_value(serde_json::json!({
                "id": "t", "title": "t", "prompt": "p", "cwd": "/w", "provider": "claude",
                "project": "w", "rex_session": "w", "headline": "",
                "state": "launching", "created_at_secs": 1, "updated_at_secs": 1,
                "facets": facets,
            }))
            .unwrap();
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/w");
            follow_record(&mut config, &task);
            config.first_login.map(|login| login.0)
        };
        assert_eq!(first(serde_json::json!({})), None);
        let named = serde_json::json!({ vapor_proto::FIRST_LOGIN: "claude:b" });
        assert_eq!(first(named).as_deref(), Some("claude:b"));
    }

    #[test]
    fn a_failing_daemon_is_asked_for_its_inbox_less_and_less_often() {
        let secs: Vec<u64> = [0, 1, 2, 3, 4, 5, 40, u32::MAX]
            .into_iter()
            .map(|failures| inbox_poll_delay(failures).as_secs())
            .collect();
        assert_eq!(secs, [5, 10, 20, 40, 60, 60, 60, 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn person_reply_wakes_coalesce_without_delaying_the_regular_inbox() {
        use std::sync::atomic::AtomicU32;
        use std::time::Duration;
        let idle = Arc::new(AtomicBool::new(true));
        let wake = Arc::new(tokio::sync::Notify::new());
        let asked = Arc::new(AtomicU32::new(0));
        let count = asked.clone();
        let fetch = move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            async { Ok(None) }
        };
        let (tx, _rx) = std::sync::mpsc::channel::<vapor_proto::InboxMessage>();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let poller = tokio::spawn(poll_inbox(
            fetch,
            idle.clone(),
            wake.clone(),
            tx,
            stopped,
            |_| unreachable!(),
        ));
        tokio::task::yield_now().await;
        for _ in 0..1_000 {
            wake.notify_one();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        for _ in 0..1_000 {
            wake.notify_one();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(asked.load(Ordering::Relaxed), 2);
        tokio::time::sleep(Duration::from_millis(4700)).await;
        assert_eq!(asked.load(Ordering::Relaxed), 3);
        idle.store(false, Ordering::Relaxed);
        wake.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(asked.load(Ordering::Relaxed), 3);
        drop(stop);
        poller.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn inbox_hints_wake_an_ordinary_poll_without_bypassing_backoff() {
        use std::time::Duration;
        let wake = Arc::new(tokio::sync::Notify::new());
        let (tx, _rx) = std::sync::mpsc::channel::<vapor_proto::InboxMessage>();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let poller = tokio::spawn(poll_inbox(
            move |poll| {
                requests.send(poll).unwrap();
                async { Err("offline".to_owned()) }
            },
            Arc::new(AtomicBool::new(true)),
            wake.clone(),
            tx,
            stopped,
            |_| unreachable!(),
        ));
        wake.notify_one();
        assert!(matches!(received.recv().await, Some(InboxPoll::Hint)));
        assert!(matches!(received.recv().await, Some(InboxPoll::Timer)));
        wake.notify_one();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(matches!(received.try_recv(), Ok(InboxPoll::BackoffHint)));
        drop(stop);
        poller.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_inbox_is_asked_only_while_the_session_is_idle() {
        use std::sync::atomic::AtomicU32;
        use std::time::Duration;

        let idle = Arc::new(AtomicBool::new(false));
        let asked = Arc::new(AtomicU32::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        let counter = Arc::clone(&asked);
        // The third and fourth asks fail, as an older or absent daemon's do; the sixth
        // has a message.
        let fetch = move |_| {
            let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
            async move {
                match n {
                    3 | 4 => Err("vapord inbox returned HTTP 404".to_owned()),
                    6 => Ok(Some(vapor_proto::InboxMessage::simple(
                        "landing/7/merged",
                        "Merged.",
                    ))),
                    _ => Ok(None),
                }
            }
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let lost = |id| panic!("{id} was handed on while the runner lived");
        let poller = tokio::spawn(poll_inbox(
            fetch,
            Arc::clone(&idle),
            Default::default(),
            tx,
            stopped,
            lost,
        ));
        let asked_after = async |wait: Duration| {
            tokio::time::sleep(wait).await;
            asked.load(Ordering::Relaxed)
        };

        // Busy: a minute passes without one request.
        assert_eq!(asked_after(Duration::from_secs(61)).await, 0);
        // Idle: one every five seconds.
        idle.store(true, Ordering::Relaxed);
        assert_eq!(asked_after(Duration::from_secs(5)).await, 1);
        assert_eq!(asked_after(Duration::from_secs(5)).await, 2);
        assert_eq!(asked_after(Duration::from_secs(5)).await, 3);
        // After a failure the next ask waits ten seconds, then twenty.
        assert_eq!(asked_after(Duration::from_secs(5)).await, 3);
        assert_eq!(asked_after(Duration::from_secs(5)).await, 4);
        assert_eq!(asked_after(Duration::from_secs(15)).await, 4);
        assert_eq!(asked_after(Duration::from_secs(5)).await, 5);
        // An answer restores the pace, and a message is handed on.
        assert!(rx.try_recv().is_err());
        assert_eq!(asked_after(Duration::from_secs(5)).await, 6);
        assert_eq!(rx.try_recv().unwrap().id, "landing/7/merged");
        // Busy again: nothing more.
        idle.store(false, Ordering::Relaxed);
        assert_eq!(asked_after(Duration::from_secs(120)).await, 6);
        // Stopped: it ends by itself.
        drop(stop);
        poller.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_inbox_message_that_arrives_after_the_runner_is_gone_is_reported_lost() {
        let idle = Arc::new(AtomicBool::new(true));
        let (tx, rx) = std::sync::mpsc::channel();
        let (_stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let lost = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&lost);
        let fetch = |_| async {
            Ok(Some(vapor_proto::InboxMessage::simple(
                "landing/7/merged",
                "Merged.",
            )))
        };
        drop(rx);
        poll_inbox(fetch, idle, Default::default(), tx, stopped, move |id| {
            sink.lock().unwrap().push(id);
        })
        .await;
        assert_eq!(*lost.lock().unwrap(), ["landing/7/merged"]);
    }

    #[tokio::test(start_paused = true)]
    async fn conversation_reset_flushes_even_while_busy() {
        use std::sync::atomic::AtomicU32;
        use std::time::Duration;

        let idle = Arc::new(AtomicBool::new(false));
        let watch = Arc::new(crate::swap::InboxWatch::default());
        let resets = Arc::new(AtomicU32::new(0));
        let (tx, _rx) = std::sync::mpsc::channel::<vapor_proto::InboxMessage>();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();

        let fetch_watch = Arc::clone(&watch);
        let fetch_resets = Arc::clone(&resets);
        let fetch = move |_| {
            let watch = Arc::clone(&fetch_watch);
            let resets = Arc::clone(&fetch_resets);
            async move {
                if let Some(epoch) = watch.pending_reset() {
                    resets.fetch_add(1, Ordering::Relaxed);
                    watch.complete_reset(epoch, crate::client::InboxReset::Cleared);
                }
                Ok(None)
            }
        };
        let pending_watch = Arc::clone(&watch);
        let poller = tokio::spawn(poll_inbox_with_reset(
            fetch,
            Arc::clone(&idle),
            move || pending_watch.pending_reset().is_some(),
            watch.wake.clone(),
            tx,
            stopped,
            |_| {},
        ));

        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(resets.load(Ordering::Relaxed), 0);

        // Requesting a reset wakes the poller and flushes even while `idle` is false.
        watch.request_reset();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(resets.load(Ordering::Relaxed), 1);
        assert_eq!(watch.pending_reset(), None);

        drop(stop);
        poller.await.unwrap();
    }

    #[test]
    fn rex_recovery_accepts_only_the_fixed_resume_command() {
        let id = "11111111-2222-4333-8444-555555555555";
        for args in [
            &["rex", "recovery", "on"][..],
            &["rex", "recovery", "on", "--continue"],
            &["rex", "recovery", "off"],
            &["rex", "restore", id],
        ] {
            assert!(parse_args(vec_s(args)).is_ok(), "{args:?}");
        }
        for args in [
            &["rex", "restore", "../outside"][..],
            &["rex", "restore", id, "extra"],
            &["rex", "recovery", "off", "--continue"],
        ] {
            assert!(parse_args(vec_s(args)).is_err(), "{args:?}");
        }
    }

    #[test]
    fn command_labels_use_only_the_parsed_action() {
        for (words, label) in [
            (&["field", "find", "private query"][..], "field find"),
            (&["field", "private"], "field"),
            (&["opencode", "status"], "opencode"),
            (&["sessions", "input", "private"], "sessions input"),
            (&["grid", "run", "--", "private"], "passive"),
            (&["history", "private"], "history"),
            (&["guide"], "guide"),
            (&["agent", "setup"], "agent setup"),
            (&["harness", "health"], "harness health"),
            (&["harness", "refresh", "grok", "--json"], "harness refresh"),
            (&["trail", "session-waits"], "trail session-waits"),
        ] {
            assert_eq!(parse_args(vec_s(words)).unwrap().label(), label);
        }
    }

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    // Rex runs these words in the tab, and `vapor` finds its way back to the same session.
    #[test]
    fn every_client_starts_here_and_never_sees_the_flag() {
        for client in Client::ALL {
            let name = client.name().to_lowercase();
            let command = parse_args(vec_s(&[&name, "--here", "--model", "a/b"])).unwrap();
            assert_eq!(command.session(), Some(client));
            let mut args = match command {
                Command::RunProvider { extra_args, .. } => extra_args,
                // It takes only words that it knows.
                command => {
                    let start = opencode::Action::Start {
                        model: Some("a/b".into()),
                        openrouter: true,
                        flags: opencode::LaunchFlags::default(),
                    };
                    assert_eq!(command, Command::OpenCode(start));
                    continue;
                }
            };
            extract_autopilot_flags(&mut args, |_| None).unwrap();
            assert_eq!(args, vec_s(&["--model", "a/b"]));
        }
        // After a bare `--` it is the client's own.
        let mut args = vec_s(&["--", "--here"]);
        extract_autopilot_flags(&mut args, |_| None).unwrap();
        assert_eq!(args, vec_s(&["--", "--here"]));
        for other in [
            &["claude-cli"][..],
            &["rex", "status"],
            &["opencode", "login"],
            &[],
        ] {
            let session = parse_args(vec_s(other))
                .ok()
                .and_then(|other| other.session());
            assert_eq!(session, None, "{other:?}");
        }
        let typed = Command::RexTyped("/tmp/typed".into());
        assert_eq!(
            parse_args(vec_s(&["rex", "typed", "/tmp/typed"])),
            Ok(typed)
        );
    }

    #[test]
    fn a_lost_response_cannot_release_input_held_by_the_terminal() {
        let mut poll = InputPoll::default();
        assert_eq!(poll.next(), Some(1));
        // An interrupted receive returned no text. There is nothing in hand.
        assert_eq!(poll.next(), Some(2));
        poll.pending = Some("person/b".into());
        assert_eq!(poll.next(), None);
        poll.finished("person/a");
        assert_eq!(poll.next(), None);
        poll.finished("person/b");
        assert_eq!(poll.next(), Some(3));
    }

    #[test]
    fn person_reply_actions_reach_the_session_input_bridge() {
        for action in ["read", "send", "status", "cancel"] {
            assert_eq!(
                parse_args(vec_s(&["sessions", "input", action, "--stdin"])).unwrap(),
                Command::SessionInput(vec_s(&[action, "--stdin"])),
            );
        }
    }

    #[test]
    fn the_bare_command_opens_the_screen_and_here_keeps_it_in_this_terminal() {
        let screen = |words: &[&str]| parse_args(vec_s(words));
        assert_eq!(screen(&[]), Ok(Command::Home { here: false }));
        for words in [&["--here"][..], &["home"]] {
            assert_eq!(screen(words), Ok(Command::Home { here: true }));
        }
        assert!(screen(&["--here", "now"]).is_err());
        assert_eq!(screen(&["rex", "open"]), Ok(Command::RexOpen));
        assert_eq!(screen(&["rex", "key"]), Ok(Command::RexKey));
    }

    #[test]
    fn the_name_and_the_flags_of_the_old_screen_open_the_new_one() {
        let tui = |flags: &[&str]| parse_args(vec_s(&[&["tui"][..], flags].concat()));
        for flags in [
            &[][..],
            &["--graphics"],
            &["--no-graphics"],
            &["--directory"],
        ] {
            assert_eq!(tui(flags), Ok(Command::Home { here: false }));
        }
        assert_eq!(tui(&["--no-graphics", "--help"]), Ok(Command::Help));
        assert!(tui(&["--unknown"]).is_err());
    }

    #[test]
    fn board_uses_the_same_field_request() {
        for name in ["board", "field"] {
            assert_eq!(
                parse_args(vec_s(&[name, "find", "--file", "src/upload.rs"])).unwrap(),
                Command::Field(vec_s(&["find", "--file", "src/upload.rs"]))
            );
        }
    }

    // [missions.reserve] A wrapper that predates extra work must see a
    // command it cannot interpret as the start of a regular session.
    #[test]
    fn a_mission_wrapper_accepts_only_its_task() {
        for provider in ProviderKind::ALL {
            let name = format!("mission-{}", provider.command());
            let name = name.as_str();
            let command = parse_args(vec_s(&[name, "--task", "work"])).unwrap();
            assert_eq!(command, Command::MissionWrapper(provider, "work".into()));
            assert!(command.session().is_none());
            for args in [
                vec![name],
                vec![name, "--task", ""],
                vec![name, "--task", "work", "--subscription"],
            ] {
                assert!(parse_args(vec_s(&args)).is_err());
            }
        }
        assert!(parse_args(vec_s(&["mission-opencode", "--task", "work"])).is_err());
    }

    #[test]
    fn parses_provider_commands() {
        assert_eq!(
            parse_args(vec_s(&["claude", "--model", "opus"])).unwrap(),
            Command::RunProvider {
                provider: ProviderKind::Claude,
                extra_args: vec_s(&["--model", "opus"]),
            }
        );
        assert_eq!(
            parse_args(vec_s(&["codex"])).unwrap(),
            Command::RunProvider {
                provider: ProviderKind::Codex,
                extra_args: vec![],
            }
        );
        assert_eq!(
            parse_args(vec_s(&["agy", "--fast"])).unwrap(),
            Command::RunProvider {
                provider: ProviderKind::Antigravity,
                extra_args: vec_s(&["--fast"]),
            }
        );
    }

    #[test]
    fn parses_opencode_without_client_argument_passthrough() {
        for action in [
            "install", "setup", "status", "login", "logout", "models", "usage", "credits",
            "resolve", "--local", "--help",
        ] {
            assert!(matches!(
                parse_args(vec_s(&["opencode", action])),
                Ok(Command::OpenCode(_))
            ));
        }
        assert_eq!(
            parse_args(vec_s(&["opencode", "--model", "qwen/coder:free"])).unwrap(),
            Command::OpenCode(opencode::Action::Start {
                model: Some("qwen/coder:free".into()),
                openrouter: true,
                flags: opencode::LaunchFlags::default(),
            })
        );
        assert_eq!(
            parse_args(vec_s(&["opencode", "--model", "a/b", "--auto"])).unwrap(),
            Command::OpenCode(opencode::Action::Start {
                model: Some("a/b".into()),
                openrouter: true,
                flags: opencode::LaunchFlags {
                    approvals: Some(crate::approvals::ApprovalMode::Auto),
                    no_auto_approve: false,
                    no_auto_continue: false,
                    zdr: true,
                },
            })
        );
        for args in [
            ["setup", "login"],
            ["setup", "auto"],
            ["setup", "credits"],
            ["setup", "local"],
            ["status", "--json"],
            ["models", "--all"],
        ] {
            assert!(matches!(
                parse_args(vec_s(&["opencode", args[0], args[1]])),
                Ok(Command::OpenCode(_))
            ));
        }
        for args in [
            vec!["setup", "login", "--yes"],
            vec!["setup", "auto", "start"],
            vec!["setup", "budget"],
            vec!["setup", "https://example.org"],
            vec!["setup", "login\n"],
            vec!["status", "--verbose"],
            vec!["--all"],
            vec!["models", "--all", "--json"],
            vec!["models", "--all\n"],
            vec!["models", "--model", "example/pin"],
            vec!["--choice", "light"],
            vec!["--min-terminal-score", "57"],
            vec!["benchmarks"],
            vec!["login", "--answer"],
            vec!["login", "--auto"],
            vec!["--prompt", "hello"],
            vec!["login", "--here"],
        ] {
            assert!(parse_args(vec_s(&[vec!["opencode"], args].concat())).is_err());
        }
    }

    #[test]
    fn parses_local_subcommands_and_labels() {
        for args in [
            &["local"][..],
            &["local", "status"],
            &["local", "status", "--json"],
            &["local", "--json"],
            &["local", "setup"],
            &["local", "setup", "--model", "qwen3.5:9b", "--yes"],
            &["local", "models"],
            &["local", "models", "--json"],
            &["local", "pull", "muse-glimmer-1.5:30b"],
            &["local", "use", "qwen3.5:9b", "--hints", "--summaries"],
            &["local", "warm"],
            &["local", "warm", "qwen3.5:4b"],
            &["local", "off"],
            &["local", "--help"],
            &["local", "setup", "--help"],
        ] {
            let cmd = parse_args(vec_s(args)).unwrap_or_else(|err| panic!("{args:?}: {err}"));
            assert!(matches!(cmd, Command::Local(_)), "{args:?}");
            assert_eq!(cmd.label(), "local");
            assert_eq!(cmd.session(), None);
        }
        assert_eq!(
            parse_args(vec_s(&["local", "setup", "--help"])).unwrap(),
            Command::Local(local::Action::Help)
        );
        for bad in [
            &["local", "unknown"][..],
            &["local", "pull", "deepseek:cloud"],
            &["local", "use"],
        ] {
            assert!(parse_args(vec_s(bad)).is_err(), "{bad:?}");
        }
    }

    // [usage.actions] A refresh never guesses which client should run.
    #[test]
    fn refresh_requires_one_subscription_client() {
        for kind in ProviderKind::ALL {
            for (name, json) in [(kind.command(), false), (kind.as_str(), true)] {
                let mut args = vec_s(&["harness", "refresh", name]);
                if json {
                    args.push("--json".into());
                }
                assert_eq!(
                    parse_args(args).unwrap(),
                    Command::PoolRefresh {
                        provider: kind,
                        json
                    }
                );
            }
        }
        for tail in [
            &[][..],
            &["--json"],
            &["opencode"],
            &["grok", "agy"],
            &["grok", "--yes"],
            &["grok", "--json", "--json"],
        ] {
            let mut args = vec_s(&["harness", "refresh"]);
            args.extend(vec_s(tail));
            assert!(parse_args(args).is_err());
        }
    }

    #[test]
    fn parses_pool_and_rex_commands() {
        assert_eq!(
            parse_args(vec_s(&["trail", "--db", "/tmp/fixture", "status"])).unwrap(),
            Command::Trail(vec_s(&["--db", "/tmp/fixture", "status"]))
        );
        assert_eq!(parse_args(vec_s(&["pool", "ls"])).unwrap(), Command::PoolLs);
        assert_eq!(
            parse_args(vec_s(&["pool", "import"])).unwrap(),
            Command::PoolImport
        );
        assert_eq!(
            parse_args(vec_s(&["pool", "status"])).unwrap(),
            Command::PoolStatus
        );
        assert_eq!(
            parse_args(vec_s(&["pool", "claim-reset", "codex:work"])).unwrap(),
            Command::PoolClaimReset {
                account_id: "codex:work".to_string(),
            }
        );
        // [usage.actions] Neither spelling accepts the old command.
        for name in ["pool", "harness"] {
            assert!(parse_args(vec_s(&[name, "hold", "claude:work"])).is_err());
            assert!(
                parse_args(vec_s(&[
                    name,
                    "hold",
                    "claude:work",
                    "--until",
                    "2000000000"
                ]))
                .is_err()
            );
        }
        assert_eq!(
            parse_args(vec_s(&["pool", "unhold", "claude:work"])).unwrap(),
            Command::PoolUnhold {
                account_id: "claude:work".to_string(),
            }
        );
        assert_eq!(
            parse_args(vec_s(&["pool", "rm", "claude:work"])).unwrap(),
            Command::PoolRm {
                account_id: "claude:work".to_string(),
                force: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["pool", "rm", "claude:work", "--force"])).unwrap(),
            Command::PoolRm {
                account_id: "claude:work".to_string(),
                force: true,
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "daemon",
                "install",
                "--listen",
                "127.0.0.1:7846",
                "--state",
                "~/.config/vapor/custom.json",
                "--force"
            ]))
            .unwrap(),
            Command::DaemonInstall(InstallOptions {
                listen: "127.0.0.1:7846".to_string(),
                state: Some("~/.config/vapor/custom.json".to_string()),
                force: true,
            })
        );
        // A forgotten path must not turn the next flag into the state file.
        assert!(parse_args(vec_s(&["daemon", "install", "--state", "--force"])).is_err());
        assert_eq!(
            parse_args(vec_s(&["daemon", "start"])).unwrap(),
            Command::DaemonStart
        );
        assert_eq!(
            parse_args(vec_s(&["daemon", "stop"])).unwrap(),
            Command::DaemonStop
        );
        assert_eq!(
            parse_args(vec_s(&["daemon", "uninstall"])).unwrap(),
            Command::DaemonUninstall
        );
        assert_eq!(
            parse_args(vec_s(&["daemon", "status"])).unwrap(),
            Command::DaemonStatus
        );
        assert_eq!(
            parse_args(vec_s(&["rex", "status"])).unwrap(),
            Command::RexStatus
        );
        assert_eq!(parse_args(vec_s(&["--help"])).unwrap(), Command::Help);
        assert_eq!(parse_args(vec_s(&["--version"])).unwrap(), Command::Version);
        for args in [vec_s(&["--version"]), vec_s(&["-V"]), vec_s(&["version"])] {
            let parsed = parse_args(args.clone());
            assert_eq!(parsed.as_ref().ok(), Some(&Command::Version));
            assert!(
                only_a_text(&args, &parsed),
                "expected no state for {args:?}"
            );
        }

        assert_eq!(
            parse_args(vec_s(&[
                "pool",
                "add",
                "--id",
                "claude:work",
                "--provider",
                "claude",
                "--label",
                "Work",
                "--config-dir",
                "/tmp/work",
                "--host",
                "mac-1"
            ]))
            .unwrap(),
            Command::PoolAdd {
                id: Some("claude:work".to_string()),
                provider: ProviderKind::Claude,
                label: Some("Work".to_string()),
                config_dir: Some("/tmp/work".to_string()),
                host: Some("mac-1".to_string()),
                email: None,
                browser_profile: None,
            }
        );
    }

    #[test]
    fn rejects_invalid_flags_and_subcommands() {
        assert!(parse_args(vec_s(&["unknown"])).is_err());
        assert!(parse_args(vec_s(&["pool"])).is_err());
        assert!(parse_args(vec_s(&["pool", "add", "--id", "only-id"])).is_err());
        assert!(parse_args(vec_s(&["pool", "claim-reset"])).is_err());
        assert_eq!(
            parse_args(vec_s(&["harness", "renew", "claude:work"])).unwrap(),
            Command::PoolRenew {
                account_id: "claude:work".to_string(),
            }
        );
        assert!(parse_args(vec_s(&["harness", "renew"])).is_err());
        assert!(parse_args(vec_s(&["harness", "renew", "claude:work", "extra"])).is_err());
        assert_eq!(
            parse_args(vec_s(&["harness", "renew", "--help"])).unwrap(),
            Command::Help
        );
        assert_eq!(
            parse_args(vec_s(&["harness", "switch", "antigravity:two"])).unwrap(),
            Command::PoolSwitch {
                account_id: "antigravity:two".to_string(),
            }
        );
        assert_eq!(
            parse_args(vec_s(&["harness", "health", "--json", "--provider", "agy"])).unwrap(),
            Command::PoolHealth {
                json: true,
                provider: Some(ProviderKind::Antigravity),
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "harness",
                "add",
                "--id",
                "antigravity:two",
                "--provider",
                "agy",
                "--label",
                "Work AGY",
                "--email",
                "two@example.com",
                "--browser-profile",
                "antigravity:two",
            ]))
            .unwrap(),
            Command::PoolAdd {
                id: Some("antigravity:two".to_string()),
                provider: ProviderKind::Antigravity,
                label: Some("Work AGY".to_string()),
                config_dir: None,
                host: None,
                email: Some("two@example.com".to_string()),
                browser_profile: Some("antigravity:two".to_string()),
            }
        );
        // Omitting --id and --label succeeds when --email is provided, and fails without an email.
        assert_eq!(
            parse_args(vec_s(&[
                "harness",
                "add",
                "--provider",
                "agy",
                "--email",
                "two@example.com",
            ]))
            .unwrap(),
            Command::PoolAdd {
                id: None,
                provider: ProviderKind::Antigravity,
                label: None,
                config_dir: None,
                host: None,
                email: Some("two@example.com".to_string()),
                browser_profile: None,
            }
        );
        assert!(
            parse_args(vec_s(&[
                "harness",
                "add",
                "--provider",
                "agy",
                "--label",
                "Work"
            ]))
            .is_err()
        );
        let bad_email = parse_args(vec_s(&[
            "harness",
            "add",
            "--provider",
            "agy",
            "--email",
            "not-an-email",
        ]))
        .unwrap_err();
        assert!(bad_email.contains("valid email"), "{bad_email}");
        assert!(parse_args(vec_s(&["pool", "hold"])).is_err());
        assert!(parse_args(vec_s(&["pool", "unhold"])).is_err());
        assert!(parse_args(vec_s(&["pool", "rm"])).is_err());
        assert!(parse_args(vec_s(&["daemon"])).is_err());
        assert!(parse_args(vec_s(&["daemon", "nope"])).is_err());
        assert!(parse_args(vec_s(&["daemon", "install", "--unknown"])).is_err());
        assert!(parse_args(vec_s(&["rex", "nope"])).is_err());
        assert!(parse_args(vec_s(&["dispatch"])).is_err());
        assert!(parse_args(vec_s(&["dispatch", "--unknown", "hi"])).is_err());
        assert!(parse_args(vec_s(&["tasks", "extra"])).is_err());
        assert!(parse_args(vec_s(&["doctor", "--unknown"])).is_err());
    }

    #[test]
    fn retired_commands_say_what_to_use() {
        for (args, say) in [
            (&["forum"][..], vapor_notify::REPORT_GONE),
            (
                &["forum", "post", "--title", "x"],
                vapor_notify::REPORT_GONE,
            ),
            (&["ask", "--forum", "Which one?"], vapor_notify::REPORT_GONE),
            (&["report", "Done", "--problem"], vapor_notify::REPORT_GONE),
            (&["report", "--help"], vapor_notify::REPORT_GONE),
            (&["files", "add", "report.md"], FILES_GONE),
        ] {
            assert_eq!(parse_args(vec_s(args)).unwrap_err(), say, "{args:?}");
            assert!(
                say.contains("Markdown") && !say.contains("left Vapor") && !say.contains("is gone"),
                "{say}"
            );
        }
        assert!(parse_args(vec_s(&["ask", "--", "--forum"])).is_ok());
    }

    #[test]
    fn parses_the_land_command() {
        assert_eq!(
            parse_args(vec_s(&["land"])).unwrap(),
            Command::Land(Vec::new())
        );
        assert_eq!(
            parse_args(vec_s(&["land", "84", "--no-merge"])).unwrap(),
            Command::Land(vec_s(&["84", "--no-merge"]))
        );
    }

    #[test]
    fn harness_resets_parses_its_flags() {
        assert_eq!(
            parse_args(vec_s(&["harness", "resets"])).unwrap(),
            Command::PoolResets {
                harness: None,
                since_days: 30,
                json: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "harness",
                "resets",
                "--harness",
                "codex:team",
                "--since",
                "400",
                "--json"
            ]))
            .unwrap(),
            Command::PoolResets {
                harness: Some("codex:team".into()),
                since_days: 400,
                json: true,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["harness", "resets", "--help"])).unwrap(),
            Command::Help
        );
        for args in [
            vec!["harness", "resets", "--since", "0"],
            vec!["harness", "resets", "--since", "401"],
            vec!["harness", "resets", "--since", "week"],
            vec!["harness", "resets", "--harness"],
            vec!["harness", "resets", "--provider", "codex"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err(), "{args:?}");
        }
    }

    fn sample_quota_history() -> vapor_proto::HarnessQuotaHistory {
        use vapor_proto::{BasisPoints, ProviderKind, QuotaResetCause};
        let id = AccountId("codex:team".into());
        let early = vapor_core::quota_history::detect_resets(
            &id,
            ProviderKind::Codex,
            Some(&serde_json::from_value(serde_json::json!({
                "observed_at_secs": 1_797_638_340u64, "groups": [], "earned_reset_available": false,
                "weekly": {"used": 10_000, "resets_at_secs": 1_797_897_600u64, "window_secs": 604_800}
            })).unwrap()),
            &serde_json::from_value(serde_json::json!({
                "observed_at_secs": 1_797_638_400u64, "groups": [], "earned_reset_available": false,
                "weekly": {"used": 0, "resets_at_secs": 1_798_243_200u64, "window_secs": 604_800}
            }))
            .unwrap(),
            1_797_638_400,
            QuotaResetCause::Observed,
        );
        let mut marks = early;
        marks.push(vapor_core::quota_history::limit_reached(
            &id,
            ProviderKind::Codex,
            None,
            1_797_700_000,
        ));
        assert_eq!(marks[0].used_before, Some(BasisPoints::FULL));
        vapor_proto::HarnessQuotaHistory {
            generated_at_secs: 1_797_800_000,
            since_secs: 1_795_208_000,
            session_limits: None,
            summaries: vapor_core::quota_history::summarize(&marks),
            marks,
        }
    }

    #[test]
    fn harness_resets_text_lists_totals_then_each_mark() {
        let text = quota_history_text(&sample_quota_history(), 30);
        assert_eq!(
            text,
            "Last 30 days\n\
             codex:team  codex  no full window: 0 resets · limits reached 1\n\
             codex:team  codex  weekly: 1 resets (1 early, 0 claimed) · average use before 100% \
             · limits reached 0 · last reset 2026-12-19 00:00Z\n\
             \n\
             2026-12-19 00:00Z  codex:team  weekly reset 100% -> 0% · 3d 0h early\n\
             2026-12-19 17:06Z  codex:team  limit reached (no full window)\n"
        );
        let empty = vapor_proto::HarnessQuotaHistory {
            marks: Vec::new(),
            summaries: Vec::new(),
            ..sample_quota_history()
        };
        assert_eq!(
            quota_history_text(&empty, 7),
            "No usage resets or reached limits in the last 7 days.\n"
        );
    }

    #[test]
    fn harness_resets_shows_session_results_even_without_login_marks() {
        use vapor_proto::pool_governor::{LimitException, LimitOutcome, SessionLimitSummary};
        let history = vapor_proto::HarnessQuotaHistory {
            marks: Vec::new(),
            summaries: Vec::new(),
            session_limits: Some(SessionLimitSummary {
                total: 31,
                went_on_without_you: 30,
                exceptions: vec![LimitException {
                    session_id: "vapor-1-2".into(),
                    task_id: Some("work-3".into()),
                    seen_at_secs: 1_797_638_400,
                    outcome: LimitOutcome::Stood,
                }],
            }),
            ..sample_quota_history()
        };
        assert_eq!(
            quota_history_text(&history, 30),
            "Last 30 days: 31 limits, 30 went on without you\n2026-12-19 00:00Z  work-3  No answer in 10 min\n"
        );
        let json = serde_json::to_value(history).unwrap();
        let limits = &json["session_limits"];
        assert_eq!(limits["total"], 31);
        assert_eq!(limits["went_on_without_you"], 30);
        assert_eq!(limits["exceptions"][0]["task_id"], "work-3");
        assert_eq!(limits["exceptions"][0]["outcome"], "stood");
    }

    #[test]
    fn harness_resets_json_names_each_field() {
        let json = serde_json::to_value(sample_quota_history()).unwrap();
        assert_eq!(
            json["marks"][0],
            serde_json::json!({
                "account_id": "codex:team",
                "provider": "codex",
                "kind": "reset",
                "window": "weekly",
                "observed_at_secs": 1_797_638_400u64,
                "previous_observed_at_secs": 1_797_638_340u64,
                "scheduled_reset_at_secs": 1_797_897_600u64,
                "used_before": 10_000,
                "used_after": 0,
                "early_by_secs": 259_200,
                "cause": "observed",
            })
        );
        assert_eq!(
            json["marks"][1],
            serde_json::json!({
                "account_id": "codex:team",
                "provider": "codex",
                "kind": "limit_reached",
                "observed_at_secs": 1_797_700_000u64,
            })
        );
        assert_eq!(json["summaries"][1]["early_resets"], 1);
        assert_eq!(json["summaries"][1]["average_used_before"], 10_000);
        let back: vapor_proto::HarnessQuotaHistory = serde_json::from_value(json).unwrap();
        assert_eq!(back, sample_quota_history());
    }

    #[test]
    fn harness_health_separates_routing_defaults_from_measured_activity() {
        use vapor_core::health::summarize_harness_health;
        use vapor_proto::{HarnessHealthEvent, HarnessHealthEventKind as Kind};
        let account: AccountRecord = serde_json::from_value(serde_json::json!({
            "id": "codex:demo", "label": "private label", "provider": "codex",
            "readiness": "ready", "active_sessions": 0, "active_frontier_sessions": 0,
            "supports_images": true
        }))
        .unwrap();
        let sample = |kind, when, value| HarnessHealthEvent {
            account_id: account.id.clone(),
            provider: account.provider,
            recorded_at_secs: when,
            kind,
            value,
        };
        let render = |events: &[HarnessHealthEvent]| {
            harness_health_row(&summarize_harness_health(&account, events, 1000))
        };
        let fresh = render(&[]);
        assert!(!fresh.contains("100%"), "{fresh}");
        assert!(!fresh.contains("private label"));
        assert!(fresh.contains("No observations"));
        assert!(fresh.contains("Measured Fuel unavailable"));
        let old = render(&[
            sample(Kind::Attempt, 699, 1),
            sample(Kind::FuelMeasuredMicro, 600, 1),
            sample(Kind::ResetObserved, 600, 1),
        ]);
        assert!(
            old.contains("No observations") && old.contains("0.000001"),
            "{old}"
        );
        assert!(old.contains("resets observed 1"));
        let active = render(&[sample(Kind::Attempt, 700, 1)]);
        assert!(
            active.contains("100%") && active.contains("attempts 1"),
            "{active}"
        );
        for (kind, expected) in [
            (Kind::AuthFailure, "sign-in failures 1"),
            (Kind::Stall, "stalls 1"),
            (Kind::TransientError, "transient errors 1"),
            (Kind::EarlyRateLimit, "early rate limits 1"),
        ] {
            let fault = render(&[sample(kind, 1000, 1)]);
            assert!(
                fault.contains(expected) && !fault.contains("100%"),
                "{fault}"
            );
        }
        let zero = render(&[sample(Kind::LatencyMs, 1000, 0)]);
        assert!(
            zero.contains("0 ms") && !zero.contains("No observations"),
            "{zero}"
        );
    }

    #[test]
    fn parses_doctor_command() {
        assert_eq!(
            parse_args(vec_s(&["doctor"])).unwrap(),
            Command::Doctor { json: false }
        );
        assert_eq!(
            parse_args(vec_s(&["doctor", "--json"])).unwrap(),
            Command::Doctor { json: true }
        );
        assert_eq!(
            parse_args(vec_s(&["doctor", "--help"])).unwrap(),
            Command::Help
        );
    }

    #[test]
    fn doctor_codex_is_opt_in_and_accepts_no_program_or_repair_flags() {
        for args in [vec!["doctor", "codex"], vec!["doctor", "codex", "--json"]] {
            assert!(parse_args(vec_s(&args)).is_ok(), "{args:?}");
        }
        for args in [
            vec!["doctor", "codex", "--repair"],
            vec!["doctor", "codex", "--json", "other"],
            vec!["doctor", "codex", "./codex"],
            vec!["doctor", "--json", "codex"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err(), "{args:?}");
        }
    }

    #[tokio::test]
    async fn a_wrapper_waits_for_a_daemon_that_is_starting_again() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&address, None).unwrap();
        let record = serde_json::json!({
            "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
            "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
        });
        let daemon = async {
            // It goes away in the middle of two requests.
            for reply in [None, None, Some("{}".to_owned()), Some(record.to_string())] {
                let accepted = tokio::time::timeout(Duration::from_secs(20), listener.accept());
                let mut stream = accepted.await.unwrap().unwrap().0;
                let mut asked = Vec::new();
                while !asked.ends_with(b"\r\n\r\n") {
                    asked.push(stream.read_u8().await.unwrap());
                }
                if let Some(body) = reply {
                    let length = body.len();
                    let reply =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{body}");
                    stream.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        };
        let ((), task) = tokio::join!(daemon, own_record(&client, "one"));
        assert_eq!(task.unwrap().prompt, "Look around");
    }

    #[test]
    fn a_dispatch_starts_in_the_shells_folder_unless_it_names_a_place() {
        let some = |word: &str| Some(word.to_owned());
        assert!(start_here(&None, &None, &None, "fix the tests"));
        assert!(!start_here(
            &some("/src/app"),
            &None,
            &None,
            "fix the tests"
        ));
        assert!(!start_here(&None, &some("app"), &None, "fix the tests"));
        assert!(!start_here(&None, &None, &None, "@app fix the tests"));
        let host = Some(HostId("studio".into()));
        assert!(!start_here(&None, &None, &host, "fix the tests"));
    }

    #[test]
    fn parses_session_resume() {
        let parse = |a: &[&str]| parse_args(vec_s(a));
        assert_eq!(
            parse(&["sessions", "resume"]).unwrap(),
            Command::SessionResume {
                ids: vec![],
                all: false
            }
        );
        assert_eq!(
            parse(&["sessions", "resume", "task-1", "task-2"]).unwrap(),
            Command::SessionResume {
                ids: vec_s(&["task-1", "task-2"]),
                all: false
            }
        );
        assert_eq!(
            parse(&["tasks", "resume", "--all"]).unwrap(),
            Command::SessionResume {
                ids: vec![],
                all: true
            }
        );
        assert!(parse(&["sessions", "resume", "--all", "task-1"]).is_err());
        assert!(parse(&["sessions", "resume", "--force"]).is_err());
    }

    #[test]
    fn sessions_never_parse_manual_titles() {
        for collection in ["sessions", "session", "tasks", "task"] {
            for title in ["My name", "--auto"] {
                assert!(parse_args(vec_s(&[collection, "rename", "task-1", title])).is_err());
            }
        }
    }

    #[test]
    fn a_receipt_check_requires_the_original_host_prompt_and_request_id() {
        use vapor_proto::dispatch::ReceiptAction;
        let key = "0123456789abcdef0123456789abcdef";
        for invalid in [
            vec![
                "dispatch",
                "--host",
                "studio",
                "--check-receipt",
                "--prompt-stdin",
            ],
            vec!["dispatch", "--request-id", key, "--prompt-stdin"],
            vec!["dispatch", "--host", "studio", "--request-id", key, "hello"],
            vec![
                "dispatch",
                "--host",
                "studio",
                "--request-id",
                "short",
                "--prompt-stdin",
            ],
            vec![
                "dispatch",
                "--host",
                "studio",
                "--request-id",
                key,
                "--request-id",
                key,
                "--prompt-stdin",
            ],
        ] {
            assert!(parse_args(vec_s(&invalid)).is_err());
        }
        let mut args = vec![
            "dispatch",
            "--host",
            "studio",
            "--prompt-stdin",
            "--request-id",
            key,
        ];
        for arg in ["--project", "-p", "--cwd", "--host"] {
            for flag in ["--request-id", "--check-receipt"] {
                let mut invalid = args.clone();
                invalid.extend([arg, flag]);
                assert!(parse_args(vec_s(&invalid)).is_err(), "{arg} {flag}");
            }
        }
        for action in [ReceiptAction::Start, ReceiptAction::Check] {
            let Command::RoutedDispatch { request, .. } = parse_args(vec_s(&args)).unwrap() else {
                panic!("expected a routed dispatch")
            };
            let receipt = request.receipt.unwrap();
            assert_eq!(receipt.id.as_str(), key);
            assert_eq!(receipt.action, action);
            args.push("--check-receipt");
        }
    }

    #[test]
    fn a_malformed_receipt_check_never_becomes_a_plain_start() {
        let lookup = [
            "--host",
            "studio",
            "--prompt-stdin",
            "--request-id",
            "0123456789abcdef0123456789abcdef",
            "--check-receipt",
        ];
        for flag in ["--project", "-p", "--cwd", "--host"] {
            for next in [
                "--provider",
                "--choice",
                "--host",
                "--project",
                "--cwd",
                "--json",
                "-p",
                "--",
            ] {
                let mut args = vec!["dispatch", flag, next, "codex"];
                args.extend(lookup);
                assert!(parse_args(vec_s(&args)).is_err(), "{args:?}");
            }
        }
        for reserved in ["--request-id", "--check-receipt"] {
            assert!(parse_args(vec_s(&["dispatch", "hello", reserved])).is_err());
            let Command::Dispatch { prompt, .. } =
                parse_args(vec_s(&["dispatch", "--", "hello", reserved])).unwrap()
            else {
                panic!("expected literal prompt")
            };
            assert_eq!(prompt, format!("hello {reserved}"));
        }
    }

    mod writing;

    #[test]
    fn a_provider_receipt_keeps_the_same_pin_on_start_and_check() {
        let base = [
            "dispatch",
            "--host",
            "studio",
            "--prompt-stdin",
            "--json",
            "--request-id",
            "0123456789abcdef0123456789abcdef",
            "--provider",
        ];
        for client in ProviderKind::ALL {
            let (provider, wire) = (client.command(), client.as_str());
            let mut args = base.to_vec();
            args.push(provider);
            for extra in [
                &["--choice", "auto"][..],
                &["--choice", "astra"],
                &["--ultra"],
                &["--provider", "agy"],
            ] {
                let mut bad = args.clone();
                bad.extend(extra);
                assert!(parse_args(vec_s(&bad)).is_err(), "{bad:?}");
            }
            for action in ["start", "check"] {
                let Command::RoutedDispatch {
                    request,
                    person_prompt: false,
                    prompt_stdin: true,
                    json: true,
                } = parse_args(vec_s(&args)).unwrap()
                else {
                    panic!("expected a routed dispatch")
                };
                let body = serde_json::to_value(request).unwrap();
                assert_eq!(body["provider"], wire);
                assert_eq!(body["receipt"]["action"], action);
                assert_eq!(body["receipt"]["id"], base[6]);
                assert_eq!(
                    body["route"],
                    serde_json::json!({"choice":"auto","ultra":false})
                );
                args.push("--check-receipt");
            }
        }
        assert!(
            parse_args(vec_s(&[
                "dispatch",
                "--prompt-stdin",
                "--provider",
                "codex"
            ]))
            .is_err()
        );
    }

    #[test]
    fn parses_device_model_choice_without_losing_the_prompt_source() {
        use vapor_proto::dispatch::ModelChoice;
        let command = parse_args(vec_s(&[
            "dispatch",
            "--host",
            "studio",
            "--choice",
            "terra",
            "--ultra",
            "--prompt-stdin",
            "--json",
        ]))
        .unwrap();
        let Command::RoutedDispatch {
            request,
            person_prompt: false,
            prompt_stdin,
            json,
        } = command
        else {
            panic!("expected a routed dispatch")
        };
        assert_eq!(request.route.choice, ModelChoice::Terra);
        assert!(request.route.ultra && prompt_stdin && json);
        assert_eq!(request.host_id, Some(HostId("studio".into())));
        assert!(request.prompt.is_empty());
        for invalid in [
            vec!["dispatch", "--choice", "typo", "hello"],
            vec![
                "dispatch",
                "--choice",
                "terra",
                "--provider",
                "codex",
                "hello",
            ],
            vec!["dispatch", "--prompt-stdin", "--", "two prompts"],
            vec!["dispatch", "--choice", "terra"],
        ] {
            assert!(parse_args(vec_s(&invalid)).is_err());
        }
    }

    #[test]
    fn parses_dispatch_tasks_and_extracts_task_flag() {
        assert_eq!(
            parse_args(vec_s(&[
                "dispatch",
                "--project",
                "vapor",
                "--cwd",
                "/tmp/vapor",
                "--provider",
                "codex",
                "fix",
                "ci",
                "lint"
            ]))
            .unwrap(),
            Command::Dispatch {
                project: Some("vapor".to_string()),
                cwd: Some("/tmp/vapor".to_string()),
                provider: Some(ProviderKind::Codex),
                host_id: None,
                prompt: "fix ci lint".to_string(),
            }
        );
        assert_eq!(parse_args(vec_s(&["tasks"])).unwrap(), Command::Tasks);
        assert_eq!(
            parse_args(vec_s(&["dispatch", "--host", "host-1", "run tests"])).unwrap(),
            Command::Dispatch {
                project: None,
                cwd: None,
                provider: None,
                host_id: Some(HostId("host-1".to_string())),
                prompt: "run tests".to_string(),
            }
        );

        let mut args = vec_s(&["--task", "task-42", "--model", "opus"]);
        let tid = extract_task_flag(&mut args).unwrap();
        assert_eq!(tid.as_deref(), Some("task-42"));
        assert_eq!(args, vec_s(&["--model", "opus"]));

        let mut eq_args = vec_s(&["--task=task-99", "--verbose"]);
        let tid2 = extract_task_flag(&mut eq_args).unwrap();
        assert_eq!(tid2.as_deref(), Some("task-99"));
        assert_eq!(eq_args, vec_s(&["--verbose"]));

        let mut bad_args = vec_s(&["--task"]);
        assert!(extract_task_flag(&mut bad_args).is_err());
    }

    /// Every retired command form next to its glossary form. Errors count too: a retired
    /// form that is wrong must fail with the same message as the glossary form.
    const RETIRED_AND_CURRENT: &[(&[&str], &[&str])] = &[
        (&["pool"], &["harness"]),
        (&["pool", "ls"], &["harness", "ls"]),
        (&["pool", "list"], &["harness", "list"]),
        (&["pool", "import"], &["harness", "import"]),
        (&["pool", "status"], &["harness", "status"]),
        (&["pool", "--help"], &["harness", "--help"]),
        (&["pool", "nope"], &["harness", "nope"]),
        (
            &[
                "pool",
                "add",
                "--id",
                "claude:work",
                "--provider",
                "claude",
                "--label",
                "Work",
            ],
            &[
                "harness",
                "add",
                "--id",
                "claude:work",
                "--provider",
                "claude",
                "--label",
                "Work",
            ],
        ),
        (
            &["pool", "add", "--id", "x"],
            &["harness", "add", "--id", "x"],
        ),
        (
            &["pool", "unhold", "claude:work"],
            &["harness", "unhold", "claude:work"],
        ),
        (
            &["pool", "rm", "claude:work", "-f"],
            &["harness", "rm", "claude:work", "-f"],
        ),
        (
            &["pool", "remove", "claude:work"],
            &["harness", "remove", "claude:work"],
        ),
        (&["pool", "rm"], &["harness", "rm"]),
        (
            &["pool", "claim-reset", "codex:work"],
            &["harness", "claim-reset", "codex:work"],
        ),
        (&["pool", "claim-reset"], &["harness", "claim-reset"]),
        (&["tasks"], &["sessions"]),
        (&["tasks", "--help"], &["sessions", "--help"]),
        (&["tasks", "extra"], &["sessions", "extra"]),
    ];

    #[test]
    fn compat_every_retired_form_parses_like_its_replacement() {
        for (retired, current) in RETIRED_AND_CURRENT {
            assert_eq!(
                parse_args(vec_s(retired)),
                parse_args(vec_s(current)),
                "{retired:?} and {current:?}"
            );
        }
        // The singular and plural spellings of a glossary command are one command.
        for (one, other) in [
            (&["harnesses", "ls"][..], &["harness", "ls"][..]),
            (&["session"], &["sessions"]),
        ] {
            assert_eq!(parse_args(vec_s(one)), parse_args(vec_s(other)));
        }

        // A retired provider flag is read as its replacement, in both spellings.
        for (retired, current) in [
            (
                &["--task", "task-42", "--model", "opus"][..],
                &["--session", "task-42", "--model", "opus"][..],
            ),
            (
                &["--task=task-99", "--verbose"],
                &["--session=task-99", "--verbose"],
            ),
            (
                &["--resume", "--task", "t"],
                &["--resume", "--session", "t"],
            ),
            (&["--task"], &["--session"]),
            (&["--task="], &["--session="]),
        ] {
            let (mut old, mut new) = (vec_s(retired), vec_s(current));
            assert_eq!(
                extract_task_flag(&mut old),
                extract_task_flag(&mut new),
                "{retired:?}"
            );
            assert_eq!(old, new, "{retired:?}");
        }

        // Every entry of the alias table is exercised above.
        for alias in crate::compat::aliases::ALIASES {
            let covered = RETIRED_AND_CURRENT
                .iter()
                .any(|(retired, _)| retired.first() == Some(&alias.retired))
                || alias.kind == crate::compat::aliases::Kind::ProviderFlag
                    && extract_task_flag(&mut vec_s(&[alias.retired, "x"])).unwrap()
                        == Some("x".to_string());
            assert!(covered, "{} has no test", alias.retired);
        }
    }

    /// The words of `text`, split where a letter, digit, or underscore ends.
    fn words(text: &str) -> impl Iterator<Item = String> + '_ {
        text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|word| !word.is_empty())
            .map(str::to_ascii_lowercase)
    }

    #[test]
    fn help_and_table_headers_show_only_glossary_names() {
        let help = crate::embedded_text::help().unwrap();
        let shown = [help.clone(), harness_table_header(), session_table_header()];
        for text in &shown {
            for word in words(text) {
                assert!(
                    !matches!(word.as_str(), "account" | "accounts" | "task" | "tasks"),
                    "retired word `{word}` in:\n{text}"
                );
            }
        }
        for alias in crate::compat::aliases::ALIASES {
            let retired = match alias.kind {
                crate::compat::aliases::Kind::Command => format!("vapor {} ", alias.retired),
                crate::compat::aliases::Kind::ProviderFlag => format!("{} ", alias.retired),
            };
            assert!(!help.contains(&retired), "help lists `{retired}`");
        }
        for current in [
            "vapor harness ls",
            "vapor harness import",
            "vapor claude [--here] [--session <session-id>]",
            "<harness-id>",
        ] {
            assert!(help.contains(current), "help lacks `{current}`");
        }
    }

    /// Only a process of this machine that still runs can write into the conversation.
    #[test]
    fn a_session_has_its_conversation_open_while_its_process_runs() {
        let here = HostId("here".into());
        let runs = serde_json::json!({
            "id": "one", "prompt": "", "title": "", "provider": "claude", "cwd": "",
            "project": "", "rex_session": "", "state": "idle", "headline": "",
            "created_at_secs": 1, "updated_at_secs": 1, "host_id": "here",
            "pid": std::process::id(),
            "facets": {vapor_proto::NATIVE_SESSION_FACET: {"id": "its-own"}},
        });
        let open = |field: &str, value: serde_json::Value| {
            let mut task = runs.clone();
            task[field] = value;
            let task = serde_json::from_value(task).unwrap();
            has_open(&task, Some(&here), "its-own")
        };
        assert!(open("state", "working".into()));
        for (field, value) in [
            ("state", "exited".into()),
            ("pid", u32::MAX.into()),
            ("pid", serde_json::Value::Null),
            ("host_id", "elsewhere".into()),
            ("facets", serde_json::json!({})),
        ] {
            assert!(!open(field, value), "{field}");
        }
    }

    #[test]
    fn sign_in_cleanup_distinguishes_a_live_session_from_an_unused_login() {
        let mut row = AccountRecord {
            facets: Default::default(),
            id: AccountId("codex:work".into()),
            label: "Work".into(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::SignedOut,
            usage: None,
            active_sessions: 1,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let note = sign_in_note(&row, 1_000).expect("a signed-out harness can have live sessions");
        assert!(note.contains("vapor sessions"));
        row.active_sessions = 0;
        assert_eq!(sign_in_note(&row, 1_000), None);
        row.active_sessions = 1;
        row.readiness = AccountReadiness::Ready;
        assert_eq!(sign_in_note(&row, 1_000), None);
    }

    // [usage.login]
    #[test]
    fn grok_sign_in_alone_does_not_confirm_a_subscription() {
        let mut row: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"grok:work", "provider":"grok", "label":"work", "readiness":"ready",
            "active_sessions":0, "active_frontier_sessions":0, "supports_images":false
        }))
        .unwrap();
        assert_eq!(harness_state(&row), "unverified");
        row.readiness = AccountReadiness::SignedOut;
        assert_eq!(harness_state(&row), "signed_out");
        row.readiness = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: vapor_providers::grok::PAYGO.into(),
        };
        assert_eq!(harness_state(&row), "blocked");
        row.readiness = AccountReadiness::Ready;
        row.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: 1,
            weekly: Some(vapor_proto::QuotaWindow {
                window_secs: 604800,
                resets_at_secs: Some(86400),
                used: vapor_proto::BasisPoints::from_percent(10),
            }),
            ..Default::default()
        });
        assert_eq!(harness_state(&row), "ready");
    }

    // [usage.actions]
    #[test]
    fn antigravity_profiles_do_not_occupy_the_shared_sign_in() {
        use vapor_proto::{AGY_DEFAULT, AGY_PROFILE, EXCLUSIVE_SLOT_FACET};
        let mut row: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"agy:work", "provider":"antigravity", "label":"work@example.com", "readiness":"ready",
            "active_sessions":0, "active_frontier_sessions":0, "supports_images":false
        }))
        .unwrap();
        assert!(uses_shared_sign_in(&row));
        assert_eq!(harness_state(&row), "ready");
        for (state, shown) in [("switching", "switching"), ("parked", "standby")] {
            row.facets.insert(
                EXCLUSIVE_SLOT_FACET.into(),
                serde_json::json!({"state":state}),
            );
            assert!(!uses_shared_sign_in(&row));
            assert_eq!(harness_state(&row), shown);
        }
        // An earlier version sees a private login as parked, even when it is ready.
        row.config_dir = Some("/profiles/work".into());
        row.facets.insert(
            AGY_PROFILE.into(),
            serde_json::json!({
                "email":"work@example.com","version":vapor_proto::AgyProfile::VERSION
            }),
        );
        row.facets.insert(AGY_DEFAULT.into(), true.into());
        assert!(!uses_shared_sign_in(&row));
        assert_eq!(harness_state(&row), "ready");
        assert_eq!(harness_notes(&row, 10), "  (private · default)");
        row.facets.insert(AGY_PROFILE.into(), false.into());
        assert!(!uses_shared_sign_in(&row));
        assert_eq!(harness_state(&row), "signed_out");
    }

    #[test]
    fn harness_notes_keep_the_alias_and_distinguish_a_login_from_an_id() {
        let mut row: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"codex:office", "provider":"codex", "label":"Work", "readiness":"ready",
            "active_sessions":1, "active_frontier_sessions":0, "supports_images":true
        }))
        .unwrap();
        assert_eq!(row.display_name(), "Work");
        assert_eq!(harness_notes(&row, 10), "");
        let mut alone = row.clone();
        alone.set_sharing(vapor_proto::Sharing::Separate);
        assert_eq!(harness_notes(&alone, 10), "  (separate)");
        // [usage.actions] Both old formats point to the same recovery in Usage.
        for until in [None, Some(90)] {
            let mut paused = row.clone();
            paused.readiness = vapor_core::ranking::hold_readiness("Review".into(), until);
            assert_eq!(format_readiness(&paused.readiness), "paused");
            assert_eq!(harness_notes(&paused, 10), "  (choose Resume in Usage)");
        }
        row.facets.insert(
            vapor_proto::NATIVE_LOGIN.into(),
            serde_json::json!({
                "email":"work@example.test", "plan":"prolite", "observed_at_secs":10,
                "same_login_as":["codex:home"]
            }),
        );
        assert_eq!(row.display_name(), "work@example.test");
        assert_eq!(
            harness_notes(&row, 10),
            "  (Pro 100 · label Work · same login as codex:home)"
        );
        row.label = "Work@example.test (local)".into();
        assert_eq!(
            harness_notes(&row, 10),
            "  (Pro 100 · same login as codex:home)"
        );
        row.readiness = AccountReadiness::SignedOut;
        let note = harness_notes(&row, 10);
        assert!(note.contains("Leave active sessions running"));
        assert!(!note.contains("Pro 100") && !note.contains("codex:home"));
        assert_eq!(row.id.0, "codex:office");
    }

    #[test]
    fn a_sign_in_note_shows_only_inside_a_week() {
        let mut row = AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:work".into()),
            label: "Work".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        assert_eq!(sign_in_note(&row, 1_000), None);
        let mut at = |secs: u64| {
            row.facets.insert(
                "vapor-claude-login".into(),
                serde_json::json!({"expires_at_secs": secs, "observed_at_secs": 900}),
            );
            sign_in_note(&row, 1_000)
        };
        assert_eq!(
            at(1_000 + 2 * 86_400 + 60).as_deref(),
            Some("sign-in expires in 2d")
        );
        assert_eq!(
            at(1_000 + 3 * 3_600).as_deref(),
            Some("sign-in expires in 3h")
        );
        assert_eq!(at(500).as_deref(), Some("sign-in expired"));
        assert_eq!(at(1_000 + 8 * 86_400), None);
    }

    /// `tests/golden/help.txt` holds the root help with the version left as `{VERSION}`.
    /// Run with `UPDATE_FIXTURES=1` to rewrite it after a deliberate change.
    #[test]
    fn help_matches_golden_file() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/help.txt");
        let actual = crate::embedded_text::help()
            .unwrap()
            .replacen(VERSION, "{VERSION}", 1)
            + "\n";
        if env::var_os("UPDATE_FIXTURES").is_some() {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &actual).unwrap();
        }
        let golden = fs::read_to_string(&path).expect("read tests/golden/help.txt");
        assert_eq!(
            actual, golden,
            "root help differs from tests/golden/help.txt"
        );
    }

    // [approvals.off]
    #[test]
    fn the_approvals_flag_turns_off_review_and_stays_out_of_the_client_arguments() {
        let mut args = vec_s(&["--approvals", "off", "--resume"]);
        let flags = extract_autopilot_flags(&mut args, |_| None).unwrap();
        assert_eq!(flags.approvals, Some(crate::approvals::ApprovalMode::Off));
        assert_eq!(args, vec_s(&["--resume"]));
    }

    #[test]
    fn autopilot_is_on_by_default_and_switched_off_by_flag_or_environment() {
        let none = |_: &str| None;
        let mut args = vec_s(&["--model", "opus"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap(),
            Autopilot {
                approve_folder: true,
                continue_turns: true,
                followup_turns: true,
                primer: true,
                approvals: None
            }
        );
        assert_eq!(args, vec_s(&["--model", "opus"]));

        let mut args = vec_s(&["--no-auto-approve", "--resume", "--no-auto-continue"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap(),
            Autopilot {
                approve_folder: false,
                continue_turns: false,
                followup_turns: false,
                primer: true,
                approvals: Some(crate::approvals::ApprovalMode::Off)
            }
        );
        assert_eq!(args, vec_s(&["--resume"]));

        let mut args = vec_s(&["--no-auto-followup"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap(),
            Autopilot {
                approve_folder: true,
                continue_turns: true,
                followup_turns: false,
                primer: true,
                approvals: None
            }
        );
        assert!(args.is_empty());

        // The environment switches each off on its own. A value that does not plainly
        // say "on" counts as off: a person who wrote `disable` did not mean "enabled".
        for off in ["0", "false", "OFF", "no", "n", "disable", "nope"] {
            let env = |name: &str| (name == "VAPOR_AUTO_APPROVE").then(|| off.to_string());
            assert_eq!(
                extract_autopilot_flags(&mut Vec::new(), env).unwrap(),
                Autopilot {
                    approve_folder: false,
                    continue_turns: true,
                    followup_turns: false,
                    primer: true,
                    approvals: Some(crate::approvals::ApprovalMode::Off)
                },
                "{off}"
            );
            let env_followup =
                |name: &str| (name == "VAPOR_AUTO_FOLLOWUP").then(|| off.to_string());
            assert_eq!(
                extract_autopilot_flags(&mut Vec::new(), env_followup).unwrap(),
                Autopilot {
                    approve_folder: true,
                    continue_turns: true,
                    followup_turns: false,
                    primer: true,
                    approvals: None
                },
                "VAPOR_AUTO_FOLLOWUP={off}"
            );
        }
        for on in ["", " 1 ", "true", "On", "yes", "enabled"] {
            let env = |name: &str| (name == "VAPOR_AUTO_CONTINUE").then(|| on.to_string());
            assert_eq!(
                extract_autopilot_flags(&mut Vec::new(), env).unwrap(),
                Autopilot {
                    approve_folder: true,
                    continue_turns: true,
                    followup_turns: true,
                    primer: true,
                    approvals: None
                },
                "{on:?}"
            );
        }

        let mut args = vec_s(&["--approvals", "review", "--approvals=nope", "--resume"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap().approvals,
            Some(crate::approvals::ApprovalMode::Off)
        );
        assert_eq!(args, vec_s(&["--resume"]));
        // Regression: the folder question's opt-outs left approvals on.
        let mut args = vec_s(&["--approvals=auto", "--no-auto-approve"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap().approvals,
            Some(crate::approvals::ApprovalMode::Off)
        );
        let off = |name: &str| (name == "VAPOR_AUTO_APPROVE").then(|| "0".to_string());
        assert_eq!(
            extract_autopilot_flags(&mut Vec::new(), off)
                .unwrap()
                .approvals,
            Some(crate::approvals::ApprovalMode::Off)
        );
        for missing in [&["--approvals"][..], &["--approvals", "--resume"]] {
            let mut args = vec_s(missing);
            assert!(
                extract_autopilot_flags(&mut args, none).is_err(),
                "{missing:?}"
            );
        }
        let mut args = vec_s(&["--approvals=review"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap().approvals,
            Some(crate::approvals::ApprovalMode::Review)
        );

        // After `--` everything is the provider's, including a look-alike flag.
        let mut args = vec_s(&["--", "--no-auto-approve"]);
        assert_eq!(
            extract_autopilot_flags(&mut args, none).unwrap(),
            Autopilot {
                approve_folder: true,
                continue_turns: true,
                followup_turns: true,
                primer: true,
                approvals: None
            }
        );
        assert_eq!(args, vec_s(&["--", "--no-auto-approve"]));

        let env = |name: &str| match name {
            "VAPOR_AUTO_APPROVE" => Some(" Off ".to_string()),
            "VAPOR_AUTO_CONTINUE" => Some("1".to_string()),
            _ => None,
        };
        let mut args = Vec::new();
        assert_eq!(
            extract_autopilot_flags(&mut args, env).unwrap(),
            Autopilot {
                approve_folder: false,
                continue_turns: true,
                followup_turns: false,
                primer: true,
                approvals: Some(crate::approvals::ApprovalMode::Off)
            }
        );
    }

    #[test]
    fn the_primer_is_on_by_default_and_switched_off_by_flag_or_environment() {
        let none = |_: &str| None;
        assert!(
            extract_autopilot_flags(&mut Vec::new(), none)
                .unwrap()
                .primer
        );
        let mut args = vec_s(&["--no-primer", "--resume", "--", "--no-primer"]);
        let autopilot = extract_autopilot_flags(&mut args, none).unwrap();
        assert!(!autopilot.primer);
        assert!(autopilot.approve_folder && autopilot.continue_turns);
        assert_eq!(args, vec_s(&["--resume", "--", "--no-primer"]));
        for off in ["0", "off", "no"] {
            let env = |name: &str| (name == "VAPOR_PRIMER").then(|| off.to_string());
            let autopilot = extract_autopilot_flags(&mut Vec::new(), env).unwrap();
            assert!(!autopilot.primer, "{off}");
            assert!(autopilot.approve_folder, "{off}");
        }
    }

    #[test]
    fn guide_prints_the_session_reference() {
        assert!(matches!(parse_args(vec_s(&["guide"])), Ok(Command::Guide)));
        assert!(parse_args(vec_s(&["guide", "extra"])).is_err());
        let guide = crate::embedded_text::guide().unwrap();
        assert!(guide.starts_with("# Working in a Vapor session"));
        assert!(guide.contains("vapor land --no-merge"));
        // [land.commit] A public destination alone never warrants asking
        // again about an authorized project workflow.
        assert!(guide.contains("public repository") && guide.contains("without asking again"));
        assert!(guide.contains("independent review and passing checks"));
        assert!(guide.contains("`vapor work`") && guide.contains("vapor work show"));
        assert!(guide.contains("vapor ask \"<question>\""));
        assert!(guide.contains("vapor msg send"));
        assert!(guide.contains("vapor sessions input snapshot --stdin"));
        assert!(!guide.contains("accepted session view"));
        assert!(!guide.contains("accepted mission view"));
        assert!(guide.contains("vapor --version"));
        assert!(guide.contains("https://github.com/vaportown/vapor/blob/main/CHANGELOG.md"));
        assert!(guide.contains("vapor bug --json"));
        assert!(!guide.contains("Forum") && !guide.contains("vapor files"));
        assert!(guide.contains("--no-primer"));
        assert!(!guide.contains('\u{2014}'), "no em dashes");
    }

    #[test]
    fn a_task_that_opted_out_gets_no_native_auto_review() {
        use crate::approvals::ApprovalMode;

        // Bare interactive sessions and dispatched tasks preserve prior opt-out rules.
        assert!(resolve_native_auto_review(
            LaunchAutoReviewScope::Interactive,
            false,
            ApprovalMode::Auto,
        ));
        assert!(!resolve_native_auto_review(
            LaunchAutoReviewScope::Interactive,
            false,
            ApprovalMode::Review,
        ));
        assert!(!resolve_native_auto_review(
            LaunchAutoReviewScope::Task { opted_out: true },
            false,
            ApprovalMode::Auto,
        ));
        assert!(resolve_native_auto_review(
            LaunchAutoReviewScope::Task { opted_out: true },
            true,
            ApprovalMode::Auto,
        ));
        assert!(resolve_native_auto_review(
            LaunchAutoReviewScope::Task { opted_out: false },
            false,
            ApprovalMode::Auto,
        ));
    }

    #[test]
    fn completions_subcommand_parses_supported_shells_and_rejects_invalid() {
        use crate::completions::{Action, Shell};

        assert_eq!(
            parse_args(["completions", "bash"].map(String::from)),
            Ok(Command::Completions(Action::Generate(Shell::Bash)))
        );
        assert_eq!(
            parse_args(["completions", "zsh"].map(String::from)),
            Ok(Command::Completions(Action::Generate(Shell::Zsh)))
        );
        assert_eq!(
            parse_args(["completions", "fish"].map(String::from)),
            Ok(Command::Completions(Action::Generate(Shell::Fish)))
        );
        assert_eq!(
            parse_args(["completions", "--help"].map(String::from)),
            Ok(Command::Completions(Action::Help))
        );

        let err = parse_args(["completions", "tcsh"].map(String::from)).unwrap_err();
        assert!(err.contains("unsupported shell `tcsh`"));

        let missing = parse_args(["completions"].map(String::from)).unwrap_err();
        assert!(missing.contains("vapor completions <bash|zsh|fish>"));

        assert!(
            crate::embedded_text::help()
                .unwrap()
                .contains("vapor completions <bash|zsh|fish>")
        );
    }
}
