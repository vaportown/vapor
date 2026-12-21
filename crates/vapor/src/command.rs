// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DAEMON_URL_ENV, DEFAULT_DAEMON_URL, VaporClient, spawn_session_task};
use crate::cloud::{
    cloud_status, link_cloud_from_stdin, login_cloud, logout_cloud, unlink_cloud_from_stdin,
};
use crate::daemon::{
    DEFAULT_LISTEN_ADDR, InstallOptions, install_daemon, restart_daemon, start_daemon,
    status_daemon, stop_daemon, uninstall_daemon,
};
use crate::doctor::{collect_doctor_report, format_doctor_report};
use crate::plugin_scaffold::{self, Scaffold};
use crate::rex::{RexEnv, rex_status_summary};
use crate::surface_session::FeedStatus;
use crate::swap::{PtySessionRunner, RunnerConfig};
use crate::terminal_reads::RexLink;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AdoptSessionRequest, AttachTaskRequest,
    ClaimResetStatus, DispatchRequest, HostId, PluginInfo, ProviderKind, TaskState,
};
use vapor_tui::{TuiAction, TuiConfig, app::workspace_read::Destination, run_tui_with_chooser};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn personal_workspace() -> bool {
    crate::client::require_person_context("Workspace").is_ok()
        && env::var_os("VAPOR_HOST_ID").is_none()
        && env::var_os(crate::client::AUTH_TOKEN_ENV).is_none()
        && env::var_os(crate::client::CLOUD_TOKEN_ENV).is_none()
}

use crate::mission_panel;
mod agent;
mod conversation;
mod opencode;
mod session_marks;
mod work_list;

#[derive(Debug)]
struct FileLock(fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // A child between fork and exec can keep the file description open.
        // Release the lock as soon as our operation ends.
        let _ = self.0.unlock();
    }
}

pub(crate) async fn active_offer(
    subject: &vapor_proto::session_approval::Subject,
) -> Option<vapor_proto::session_input::Availability> {
    use vapor_tui::app::reply::{InputRequest, InputResponse};
    match conversation::input(&InputRequest::Read(subject.clone())).await? {
        InputResponse::Offer(offer) => Some(offer),
        InputResponse::Receipt(_) => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Agent(ProviderKind),
    OpenCode(opencode::Action),
    Trail(Vec<String>),
    Panel(Vec<String>),
    Notes(Vec<String>),
    Links(Vec<String>),
    History(Vec<String>),
    Field(Vec<String>),
    Sync(Vec<String>),
    SessionsView(Vec<String>),
    SessionApproval(Vec<String>),
    SessionInput(Vec<String>),
    FuelView(Vec<String>),
    Workflow(Vec<String>),
    Event(Vec<String>),
    Trigger(Vec<String>),
    Backup(Vec<String>),
    Files(Vec<String>),
    Directory,
    Notification(Vec<String>),
    Presence(Vec<String>),
    Attention(Vec<String>),
    Connection(Vec<String>),
    Ask(Vec<String>),
    Report(Vec<String>),
    Land(Vec<String>),
    Msg(Vec<String>),
    Prs(Vec<String>),
    ApproveHook(Vec<String>),
    ForumShow {
        id: String,
        location_only: bool,
    },
    ForumStart(String),
    ForumPost,
    /// `vapor guide`: the reference for an agent working in a Vapor session.
    Guide,
    Mission(Vec<String>),
    Routing(Vec<String>),
    Search {
        query: String,
        project: Option<String>,
    },
    IndexMedia {
        path: PathBuf,
        project: Option<String>,
    },
    Help,
    Version,
    Tui {
        override_graphics: Option<bool>,
        first_run: bool,
    },
    NativeResumeWrapper {
        task_id: String,
    },
    ModelWrapper {
        provider: ProviderKind,
        task_id: String,
    },
    RunProvider {
        provider: ProviderKind,
        extra_args: Vec<String>,
    },
    PoolLs,
    PoolAdd {
        id: Option<String>,
        provider: ProviderKind,
        label: String,
        config_dir: Option<String>,
        host: Option<String>,
        email: Option<String>,
        browser_profile: Option<String>,
    },
    PoolImport,
    PoolStatus,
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
    PoolHold {
        account_id: String,
        reason: Option<String>,
        /// Lift the hold by itself at this time (Unix seconds).
        until: Option<u64>,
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
    PoolRenew {
        account_id: String,
    },
    DaemonInstall(InstallOptions),
    DaemonStart,
    DaemonRestart {
        force: bool,
    },
    DaemonStop,
    DaemonUninstall,
    DaemonStatus,
    Login {
        url: Option<String>,
    },
    Logout,
    CloudStatus,
    CloudLink,
    CloudUnlink,
    PluginLs,
    PluginTest {
        name: String,
    },
    PluginReload,
    PluginBundle(Vec<String>),
    PluginRegistry(String, Option<serde_json::Value>),
    /// Write an editable copy of a built-in into the plugins folder.
    PluginEject {
        builtin: String,
        force: bool,
        dir: Option<PathBuf>,
    },
    /// Scaffold a new plugin in the plugins folder.
    PluginNew {
        name: String,
        scaffold: Scaffold,
        force: bool,
        dir: Option<PathBuf>,
    },
    RexStatus,
    RexArrange,
    RexRecovery(Option<bool>),
    RexRestore(String),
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
    /// Resume lost sessions: `ids`, every one with `all`, or with neither, list them.
    SessionResume {
        ids: Vec<String>,
        all: bool,
    },
    DescribeFact,
    LocalFacts,
    Health(crate::health::Request),
    HostHealth,
    HostHealthRecord(crate::host_health::Recording),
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

fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(Command::Tui {
            override_graphics: None,
            first_run: true,
        });
    };

    match crate::compat::aliases::command(first.as_str()) {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "tui" => parse_tui_args(iter),
        "opencode" => opencode::parse(iter.collect()).map(Command::OpenCode),
        "agent" => match (iter.next().as_deref(), iter.next().as_deref(), iter.next()) {
            (Some(name @ ("claude" | "codex" | "agy")), Some("--stdio"), None) => {
                Ok(Command::Agent(parse_provider(name)?))
            }
            _ => Err("usage: vapor agent <claude|codex|agy> --stdio".into()),
        },
        "panel" => Ok(Command::Panel(iter.collect())),
        "notes" => Ok(Command::Notes(iter.collect())),
        "links" => Ok(Command::Links(iter.collect())),
        "history" => Ok(Command::History(iter.collect())),
        "workflow" => Ok(Command::Workflow(iter.collect())),
        "field" => Ok(Command::Field(iter.collect())),
        "sync" => Ok(Command::Sync(iter.collect())),
        "trail" => Ok(Command::Trail(iter.collect())),
        "event" | "events" => Ok(Command::Event(iter.collect())),
        "backup" => Ok(Command::Backup(iter.collect())),
        "files" => Ok(Command::Files(iter.collect())),
        "trigger" | "triggers" => Ok(Command::Trigger(iter.collect())),
        "notification" | "notifications" => Ok(Command::Notification(iter.collect())),
        "presence" => Ok(Command::Presence(iter.collect())),
        "attention" => Ok(Command::Attention(iter.collect())),
        "connection" | "connections" => Ok(Command::Connection(iter.collect())),
        "ask" => Ok(Command::Ask(iter.collect())),
        "report" => Ok(Command::Report(iter.collect())),
        "land" => Ok(Command::Land(iter.collect())),
        "msg" | "message" => Ok(Command::Msg(iter.collect())),
        "prs" | "pr" => Ok(Command::Prs(iter.collect())),
        "approve-hook" => Ok(Command::ApproveHook(iter.collect())),
        "forum" => {
            let usage = "usage: vapor forum post --json-stdin, vapor forum show post/<id> [--json | --location-json] or vapor forum start post/<id> --json-stdin";
            let action = iter.next().ok_or(usage)?;
            let reference = iter.next().ok_or(usage)?;
            if action == "post" && reference == "--json-stdin" && iter.next().is_none() {
                return Ok(Command::ForumPost);
            }
            let id = reference
                .strip_prefix("post/")
                .filter(|id| vapor_proto::valid_forum_post_id(id))
                .ok_or(usage)?;
            if action == "start"
                && iter.next().as_deref() == Some("--json-stdin")
                && iter.next().is_none()
            {
                return Ok(Command::ForumStart(id.to_owned()));
            }
            if action != "show" {
                return Err(usage.into());
            }
            let location_only = match iter.next().as_deref() {
                None | Some("--json") => false,
                Some("--location-json") => true,
                _ => return Err(usage.into()),
            };
            if iter.next().is_some() {
                return Err(usage.into());
            }
            Ok(Command::ForumShow {
                id: id.to_owned(),
                location_only,
            })
        }
        "guide" => match iter.next().as_deref() {
            None => Ok(Command::Guide),
            Some("-h" | "--help") => Ok(Command::Help),
            Some(flag) => Err(format!("unexpected argument `{flag}` for `vapor guide`")),
        },
        "routing" => Ok(Command::Routing(iter.collect())),
        "mission" | "missions" => Ok(Command::Mission(iter.collect())),
        "native-resume-wrapper" => match (iter.next(), iter.next()) {
            (Some(task_id), None) if !task_id.is_empty() => {
                Ok(Command::NativeResumeWrapper { task_id })
            }
            _ => Err("A native resume wrapper requires its task ID.".into()),
        },
        "model-wrapper" => {
            let args: Vec<_> = iter.collect();
            let [provider, flag, task_id] = args.as_slice() else {
                return Err("A selected-model wrapper requires a provider and a task.".into());
            };
            if flag != "--task" || task_id.is_empty() {
                return Err("Missing selected-model task.".into());
            }
            Ok(Command::ModelWrapper {
                provider: parse_provider(provider)?,
                task_id: task_id.clone(),
            })
        }
        "claude" => Ok(Command::RunProvider {
            provider: ProviderKind::Claude,
            extra_args: iter.collect(),
        }),
        "codex" => Ok(Command::RunProvider {
            provider: ProviderKind::Codex,
            extra_args: iter.collect(),
        }),
        "agy" | "antigravity" => Ok(Command::RunProvider {
            provider: ProviderKind::Antigravity,
            extra_args: iter.collect(),
        }),
        "harness" | "harnesses" => parse_pool_args(iter),
        "daemon" => parse_daemon_args(iter),
        "plugin" | "plugins" => parse_plugin_args(iter),
        "rex" => parse_rex_args(iter),
        "dispatch" => parse_dispatch_args(iter),
        "fuel" if iter.next().as_deref() == Some("view") => Ok(Command::FuelView(iter.collect())),
        "sessions" | "session" => match iter.next().as_deref() {
            None => Ok(Command::Tasks),
            Some("view") => Ok(Command::SessionsView(iter.collect())),
            Some("approve") => Ok(Command::SessionApproval(iter.collect())),
            Some("input") => Ok(Command::SessionInput(iter.collect())),
            Some("-h" | "--help") => Ok(Command::Help),
            Some("resume") => parse_session_resume_args(iter),
            Some(flag) => Err(format!("unexpected argument `{flag}` for `vapor sessions`")),
        },
        "search" | "index-media" => {
            let media = first == "index-media";
            let usage = if media {
                "usage: vapor index-media <file> [--project <name>]"
            } else {
                "usage: vapor search <query> [--project <name>]"
            };
            let query = iter.next().filter(|q| !q.trim().is_empty()).ok_or(usage)?;
            let project = match iter.next().as_deref() {
                None => None,
                Some("--project") => Some(iter.next().ok_or("missing project name")?),
                Some(_) => return Err(usage.into()),
            };
            if iter.next().is_some() {
                return Err(usage.into());
            }
            if media {
                Ok(Command::IndexMedia {
                    path: query.into(),
                    project,
                })
            } else {
                Ok(Command::Search { query, project })
            }
        }
        "describe" => match (iter.next().as_deref(), iter.next().as_deref(), iter.next()) {
            (Some("fact"), None | Some("--json"), None) => Ok(Command::DescribeFact),
            _ => Err("usage: vapor describe fact [--json]".into()),
        },
        "facts" => match (iter.next().as_deref(), iter.next()) {
            (None | Some("--json"), None) => Ok(Command::LocalFacts),
            _ => Err("usage: vapor facts [--json]".into()),
        },
        "health" => crate::health::Request::parse(iter).map(Command::Health),
        "host" => match (iter.next().as_deref(), iter.next().as_deref()) {
            (Some("health"), None | Some("--json")) if iter.next().is_none() => {
                Ok(Command::HostHealth)
            }
            (Some("health"), Some("record")) => {
                crate::host_health::Recording::parse(iter).map(Command::HostHealthRecord)
            }
            _ => Err(crate::host_health::USAGE.into()),
        },
        "doctor" => parse_doctor_args(iter),
        "update" | "self-update" => Ok(Command::Update(iter.collect())),
        "login" => parse_login_args(iter),
        "logout" => {
            if let Some(flag) = iter.next() {
                if matches!(flag.as_str(), "-h" | "--help") {
                    return Ok(Command::Help);
                }
                return Err(format!("unexpected argument `{flag}` for `vapor logout`"));
            }
            Ok(Command::Logout)
        }
        "cloud" => parse_cloud_args(iter),
        "telemetry" => Ok(Command::Telemetry(iter.collect())),
        "completions" => crate::completions::parse_args(iter).map(Command::Completions),
        other => Err(format!(
            "unknown subcommand `{other}` (run `vapor --help` for usage)"
        )),
    }
}

// spec[impl app.native.local+3]
fn tui_apps_path(daemon: &str, personal: bool, data: Option<PathBuf>) -> Option<PathBuf> {
    if !personal || daemon.trim_end_matches('/') != DEFAULT_DAEMON_URL {
        return None;
    }
    data.map(|root| root.join("apps"))
}

fn parse_tui_args<I>(iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut override_graphics: Option<bool> = None;
    let mut iter = iter.peekable();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--directory" if override_graphics.is_none() && iter.peek().is_none() => {
                return Ok(Command::Directory);
            }
            "--no-graphics" => override_graphics = Some(false),
            "--graphics" => override_graphics = Some(true),
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                return Err(format!("unknown flag `{other}` for `vapor tui`"));
            }
        }
    }
    Ok(Command::Tui {
        override_graphics,
        first_run: false,
    })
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
            (Some("-h" | "--help"), None) => Ok(Command::Help),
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

fn parse_login_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let mut url: Option<String> = None;
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--url" => {
                url = Some(next_flag_value(&mut iter, "--url")?);
            }
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                return Err(format!("unknown flag `{other}` for `vapor login`"));
            }
        }
    }
    Ok(Command::Login { url })
}

fn parse_cloud_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let Some(sub) = iter.next() else {
        return Err("missing `cloud` subcommand (expected: status)".to_string());
    };
    match sub.as_str() {
        "link" => {
            if iter.next().as_deref() != Some("--json-stdin") || iter.next().is_some() {
                return Err(
                    "use `vapor cloud link --json-stdin` with a credential JSON document on stdin"
                        .to_string(),
                );
            }
            Ok(Command::CloudLink)
        }
        "unlink" => {
            if iter.next().as_deref() != Some("--json-stdin") || iter.next().is_some() {
                return Err("use `vapor cloud unlink --json-stdin` with a credential JSON document on stdin".to_string());
            }
            Ok(Command::CloudUnlink)
        }
        "status" => {
            if let Some(flag) = iter.next() {
                if matches!(flag.as_str(), "-h" | "--help") {
                    return Ok(Command::Help);
                }
                return Err(format!(
                    "unexpected argument `{flag}` for `vapor cloud status`"
                ));
            }
            Ok(Command::CloudStatus)
        }
        "-h" | "--help" => Ok(Command::Help),
        other => Err(format!(
            "unknown `cloud` subcommand `{other}` (expected: status)"
        )),
    }
}

fn parse_pool_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let Some(sub) = iter.next() else {
        return Err(
            "missing `harness` subcommand (expected: ls, add, import, status, health, resets, switch, hold, unhold, rm, claim-reset, renew)"
                .to_string(),
        );
    };

    match sub.as_str() {
        "ls" | "list" => Ok(Command::PoolLs),
        "import" => Ok(Command::PoolImport),
        "status" => Ok(Command::PoolStatus),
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
                    "-h" | "--help" => return Ok(Command::Help),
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
                    "-h" | "--help" => return Ok(Command::Help),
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
            let Some(account_id) = iter.next().filter(|v| !v.is_empty()) else {
                return Err(format!("missing `<harness-id>` for `vapor harness {sub}`"));
            };
            if matches!(account_id.as_str(), "-h" | "--help") {
                return Ok(Command::Help);
            }
            if let Some(extra) = iter.next() {
                return Err(format!(
                    "unexpected argument `{extra}` for `vapor harness {sub}`"
                ));
            }
            Ok(Command::PoolSwitch { account_id })
        }
        "hold" => {
            let Some(account_id) = iter.next().filter(|v| !v.is_empty()) else {
                return Err("missing `<harness-id>` for `vapor harness hold`".to_string());
            };
            if matches!(account_id.as_str(), "-h" | "--help") {
                return Ok(Command::Help);
            }
            let mut reason: Option<String> = None;
            let mut until: Option<u64> = None;
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--reason" => {
                        reason = Some(next_flag_value(&mut iter, "--reason")?);
                    }
                    "--until" => {
                        let when = next_flag_value(&mut iter, "--until")?;
                        until = Some(parse_until(&when)?);
                    }
                    "-h" | "--help" => return Ok(Command::Help),
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor harness hold`"));
                    }
                }
            }
            Ok(Command::PoolHold {
                account_id,
                reason,
                until,
            })
        }
        "unhold" => {
            let Some(account_id) = iter.next().filter(|v| !v.is_empty()) else {
                return Err("missing `<harness-id>` for `vapor harness unhold`".into());
            };
            if matches!(account_id.as_str(), "-h" | "--help") {
                return Ok(Command::Help);
            }
            if let Some(extra) = iter.next() {
                return Err(format!(
                    "unexpected argument `{extra}` for `vapor harness unhold`"
                ));
            }
            Ok(Command::PoolUnhold { account_id })
        }
        "rm" | "remove" => {
            let mut account_id: Option<String> = None;
            let mut force = false;
            for arg in iter {
                match arg.as_str() {
                    "--force" | "-f" => force = true,
                    "-h" | "--help" => return Ok(Command::Help),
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
        "claim-reset" | "renew" => {
            let Some(account_id) = iter.next().filter(|v| !v.is_empty()) else {
                return Err(format!("missing `<harness-id>` for `vapor harness {sub}`"));
            };
            if matches!(account_id.as_str(), "-h" | "--help") {
                return Ok(Command::Help);
            }
            if let Some(extra) = iter.next() {
                return Err(format!(
                    "unexpected argument `{extra}` for `vapor harness {sub}`"
                ));
            }
            Ok(if sub == "renew" {
                Command::PoolRenew { account_id }
            } else {
                Command::PoolClaimReset { account_id }
            })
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
                    "-h" | "--help" => return Ok(Command::Help),
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor harness add`"));
                    }
                }
            }

            let provider = provider.ok_or_else(|| {
                "missing required flag `--provider <claude|codex|agy>`".to_string()
            })?;
            let label = label.or_else(|| email.clone()).ok_or_else(|| {
                "missing required flag `--label <label>` (or pass `--email <email>`)".to_string()
            })?;
            if id.is_none()
                && vapor_providers::import::slugify_email(email.as_deref().unwrap_or(&label))
                    .is_none()
            {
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
            "unknown `harness` subcommand `{other}` (expected: ls, add, import, status, health, switch, hold, unhold, rm, claim-reset, renew)"
        )),
    }
}

fn parse_daemon_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let Some(sub) = iter.next() else {
        return Err(
            "missing `daemon` subcommand (expected: install, start, stop, uninstall, status)"
                .to_string(),
        );
    };

    match sub.as_str() {
        "install" => {
            let mut opts = InstallOptions {
                listen: DEFAULT_LISTEN_ADDR.to_string(),
                state: None,
                force: false,
                relay_content: None,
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
                    "--relay-content" | "--no-relay-content" => {
                        if opts.relay_content.is_some() {
                            return Err(
                                "choose `--relay-content` or `--no-relay-content` once".to_string()
                            );
                        }
                        opts.relay_content = Some(flag == "--relay-content");
                    }
                    "-h" | "--help" => return Ok(Command::Help),
                    other => {
                        return Err(format!("unknown flag `{other}` for `vapor daemon install`"));
                    }
                }
            }
            Ok(Command::DaemonInstall(opts))
        }
        "start" => Ok(Command::DaemonStart),
        "restart" => match iter.next().as_deref() {
            None => Ok(Command::DaemonRestart { force: false }),
            Some("--force") => Ok(Command::DaemonRestart { force: true }),
            Some("-h" | "--help") => Ok(Command::Help),
            Some(other) => Err(format!("unknown flag `{other}` for `vapor daemon restart`")),
        },
        "stop" => Ok(Command::DaemonStop),
        "uninstall" => Ok(Command::DaemonUninstall),
        "status" => Ok(Command::DaemonStatus),
        "-h" | "--help" => Ok(Command::Help),
        other => Err(format!(
            "unknown `daemon` subcommand `{other}` (expected: install, start, restart, stop, uninstall, status)"
        )),
    }
}

/// `vapor sessions resume [<session-id>... | <conversation-id>... | --all]`; with neither,
/// list what can be resumed.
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

/// The flags `plugin eject` and `plugin new` share, plus `--capability` / `--events`.
struct ScaffoldFlags {
    events: Option<Vec<String>>,
    capability: Option<String>,
    force: bool,
    positional: Vec<String>,
    dir: Option<PathBuf>,
}

fn parse_scaffold_flags<I>(iter: I, command: &str) -> Result<ScaffoldFlags, String>
where
    I: Iterator<Item = String>,
{
    let mut flags = ScaffoldFlags {
        positional: Vec::new(),
        force: false,
        dir: None,
        capability: None,
        events: None,
    };
    let mut iter = iter.peekable();
    while let Some(arg) = iter.next() {
        let mut value = |flag: &str| {
            iter.next()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("`{flag}` needs a value for `vapor plugin {command}`"))
        };
        match arg.as_str() {
            "--force" => flags.force = true,
            "--dir" => flags.dir = Some(PathBuf::from(value("--dir")?)),
            "--capability" if command == "new" => flags.capability = Some(value("--capability")?),
            "--events" if command == "new" => {
                flags.events = Some(
                    value("--events")?
                        .split(',')
                        .map(|event| event.trim().to_string())
                        .filter(|event| !event.is_empty())
                        .collect(),
                );
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "unknown flag `{other}` for `vapor plugin {command}`"
                ));
            }
            _ => flags.positional.push(arg),
        }
    }
    Ok(flags)
}

fn parse_plugin_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    const EXPECTED: &str = "expected: ls, test, reload, new, eject, inspect, install, registry";
    let Some(sub) = iter.next() else {
        return Err(format!("missing `plugin` subcommand ({EXPECTED})"));
    };
    match sub.as_str() {
        "registry" => {
            let args = iter.collect::<Vec<_>>();
            match args.as_slice(){
                [action] if action=="list"=>Ok(Command::PluginRegistry("list".into(),None)),
                [action,id,version,sha] if action=="preview"=>Ok(Command::PluginRegistry(action.clone(),Some(serde_json::json!({"id":id,"version":version,"sha256":sha})))),
                [action,id,version,sha,token,flag] if action=="install" && flag=="--approve" =>Ok(Command::PluginRegistry(action.clone(),Some(serde_json::json!({"id":id,"version":version,"sha256":sha,"approve_permissions":true,"approval_token":token})))),
                _=>Err("usage: vapor plugin registry list | preview <id> <version> <sha256> | install <id> <version> <sha256> <approval-token> --approve".into()),
            }
        }
        "ls" | "list" => Ok(Command::PluginLs),
        "install" | "inspect" => {
            let args = std::iter::once(sub).chain(iter).collect::<Vec<_>>();
            if args.len() < 3 || args.len() > 4 {
                return Err("usage: vapor plugin <inspect|install> <file.vpkg> <publisher-public-key> [--approve]".into());
            }
            Ok(Command::PluginBundle(args))
        }
        "reload" => match iter.next() {
            None => Ok(Command::PluginReload),
            Some(extra) => Err(format!(
                "unexpected argument `{extra}` for `vapor plugin reload`"
            )),
        },
        "eject" => {
            let flags = parse_scaffold_flags(iter, "eject")?;
            let [builtin] = flags.positional.as_slice() else {
                return Err(format!(
                    "usage: vapor plugin eject <built-in> [--force] [--dir <plugins-dir>] (built-ins: {})",
                    plugin_scaffold::EJECTABLE.join(", ")
                ));
            };
            // Fail on a name that cannot be ejected before touching anything.
            plugin_scaffold::eject_files(builtin)?;
            Ok(Command::PluginEject {
                builtin: builtin
                    .strip_prefix("builtin:")
                    .unwrap_or(builtin)
                    .to_string(),
                force: flags.force,
                dir: flags.dir,
            })
        }
        "new" => {
            let flags = parse_scaffold_flags(iter, "new")?;
            let [name] = flags.positional.as_slice() else {
                return Err(
                    "usage: vapor plugin new <name> [--capability name_task | --events a,b] [--force] [--dir <plugins-dir>]"
                        .to_string(),
                );
            };
            plugin_scaffold::validate_plugin_name(name)?;
            let scaffold = match (flags.capability, flags.events) {
                (Some(_), Some(_)) => {
                    return Err("pass `--capability` or `--events`, not both".to_string());
                }
                (Some(capability), None) => {
                    plugin_scaffold::validate_capability(&capability)?;
                    Scaffold::Capability(capability)
                }
                (None, Some(events)) => {
                    plugin_scaffold::validate_events(&events)?;
                    Scaffold::Events(events)
                }
                (None, None) => Scaffold::Events(vec!["task_lifecycle".to_string()]),
            };
            Ok(Command::PluginNew {
                name: name.clone(),
                scaffold,
                force: flags.force,
                dir: flags.dir,
            })
        }
        "test" => {
            let Some(name) = iter.next().filter(|v| !v.is_empty()) else {
                return Err("missing `<name>` for `vapor plugin test`".to_string());
            };
            if matches!(name.as_str(), "-h" | "--help") {
                return Ok(Command::Help);
            }
            if let Some(extra) = iter.next() {
                return Err(format!(
                    "unexpected argument `{extra}` for `vapor plugin test`"
                ));
            }
            Ok(Command::PluginTest { name })
        }
        "-h" | "--help" => Ok(Command::Help),
        other => Err(format!(
            "unknown `plugin` subcommand `{other}` ({EXPECTED})"
        )),
    }
}

fn parse_rex_args<I>(mut iter: I) -> Result<Command, String>
where
    I: Iterator<Item = String>,
{
    let args: Vec<_> = iter.by_ref().take(4).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["status"] => Ok(Command::RexStatus),
        ["arrange", "--stdin"] => Ok(Command::RexArrange),
        ["recovery", "on"] => Ok(Command::RexRecovery(Some(false))),
        ["recovery", "on", "--continue"] => Ok(Command::RexRecovery(Some(true))),
        ["recovery", "off"] => Ok(Command::RexRecovery(None)),
        ["restore", id] if vapor_providers::trail::uuid(id) => {
            Ok(Command::RexRestore((*id).into()))
        }
        ["-h" | "--help"] | ["recovery", "--help"] => Ok(Command::Help),
        _ => Err(
            "Usage: vapor rex status | arrange --stdin | recovery on [--continue] | recovery off"
                .into(),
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
                .filter(|v| !v.is_empty())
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

/// A time for `--until`: RFC 3339 with its offset (`2026-12-14T23:00:00-04:00`) or Unix
/// seconds.
fn parse_until(when: &str) -> Result<u64, String> {
    let when = when.trim();
    when.parse::<u64>()
        .ok()
        .or_else(|| vapor_providers::antigravity::parse_rfc3339_to_unix_secs(when))
        .ok_or_else(|| {
            format!(
                "`--until` takes a time like 2026-12-14T23:00:00-04:00 or Unix seconds, not `{when}`"
            )
        })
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
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude_code" | "claude-code" => Ok(ProviderKind::Claude),
        "codex" => Ok(ProviderKind::Codex),
        "agy" | "antigravity" => Ok(ProviderKind::Antigravity),
        other => Err(format!(
            "invalid provider `{other}` (expected: claude, codex, agy)"
        )),
    }
}

#[tokio::main]
pub async fn run_from_env() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    // A daemon may probe a co-installed wrapper before creating a task.
    if args == ["model-wrapper", "--probe"] {
        return ExitCode::SUCCESS;
    }
    // A running session asks a newer release whether it reads its handover.
    if let [check, protocol] = args.as_slice()
        && check == crate::swap::handover::CHECK_COMMAND
    {
        return if crate::swap::handover::accepts(protocol) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }
    // A handed-over session draws only what its client draws.
    let handed = env::var_os(crate::swap::handover::HANDOVER_ENV).is_some();
    if let Some(hint) = crate::compat::aliases::hint(&args)
        && !handed
        && std::io::IsTerminal::is_terminal(&std::io::stderr())
    {
        eprintln!("{hint}");
    }
    // A standalone OpenCode tool has no scoped Vapor identity. Only
    // display bundled information, before opening any personal state.
    if env::var_os(opencode::CHILD).is_some() {
        let result = match parse_args(args) {
            Ok(cmd @ (Command::Guide | Command::Help | Command::Version
                | Command::OpenCode(opencode::Action::Help | opencode::Action::Benchmarks { .. }))) => run_command(cmd).await,
            _ => Err("OpenCode tools have no Vapor session access. Run this command from a personal terminal.".into()),
        };
        return match result {
            Ok(0) => ExitCode::SUCCESS,
            Ok(_) => ExitCode::FAILURE,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        };
    }
    let telemetry = crate::telemetry::begin(&args);
    let cmd = match parse_args(args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            telemetry.finish(crate::telemetry::Outcome::Usage);
            return ExitCode::from(2);
        }
    };

    if !telemetry.is_trail_wait_report()
        && !handed
        && !matches!(
            cmd,
            Command::Agent(_)
                | Command::OpenCode(_)
                | Command::Update(_)
                | Command::Backup(_)
                | Command::Sync(_)
                | Command::Version
                | Command::Help
                | Command::Completions(_)
                | Command::DescribeFact
                | Command::LocalFacts
                | Command::CodexDoctor { .. }
                | Command::SessionsView(_)
                | Command::SessionApproval(_)
                | Command::SessionInput(_)
                | Command::FuelView(_)
                | Command::Workflow(_)
                | Command::Health(_)
                | Command::HostHealth
                | Command::HostHealthRecord(_)
        )
    {
        crate::update_cli::daily_notice();
    }
    match run_command(cmd).await {
        Ok(code) => {
            telemetry.finish(crate::telemetry::Outcome::Exit(code));
            ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1))
        }
        Err(err) => {
            use std::io::Write;
            // The terminal that closed during the command can also own stderr.
            let _ = writeln!(std::io::stderr(), "error: {err}");
            telemetry.finish(crate::telemetry::Outcome::Failed);
            ExitCode::from(1)
        }
    }
}

// spec[impl health.sample.evidence]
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
    if history.marks.is_empty() {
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
        group.map_or_else(|| name.to_owned(), |g| format!("{g} {name}"))
    };
    let _ = writeln!(text, "Last {since_days} days");
    for row in &history.summaries {
        let _ = write!(
            text,
            "{}  {}  {}: {} resets",
            row.account_id.0,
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
                mark.account_id.0,
                percent(mark.used_before),
                percent(mark.used_after)
            ),
            QuotaMarkKind::LimitReached => {
                write!(
                    text,
                    "{when}  {}  limit reached ({window})",
                    mark.account_id.0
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
    let mut text = format!("{}  {}{slot}", row.account_id.0, row.provider.as_str());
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
        Command::OpenCode(action) => opencode::run(action).await,
        Command::Agent(provider) => agent::run(provider).await,
        Command::Panel(args) => crate::panel::run(&args).await,
        Command::Notes(args) => crate::panel::library("notes", &args).await,
        Command::Links(args) => crate::panel::library("links", &args).await,
        Command::History(args) => crate::history_cli::run(&args).await,
        Command::Workflow(args) => crate::workflow_cli::run(&args),
        Command::Field(args) => crate::field_cli::run(&args).await,
        Command::Sync(args) => crate::sync_cli::run(&args).await,
        Command::FuelView(args) => crate::fuel_view::run(&args).await,
        Command::SessionsView(args) => crate::sessions_view::run(&args).await,
        Command::SessionApproval(args) => crate::session_approval::run(&args).await,
        Command::SessionInput(args) => crate::session_approval::input(&args).await,
        Command::Trail(args) => crate::trail::run(args).await,
        Command::Event(args) => crate::event_cli::run(&args).await,
        Command::Backup(args) => crate::backup_cli::run(&args),
        Command::Files(args) => crate::file_cli::run(&args).await,
        Command::Directory => crate::file_cli::directory::terminal().await,
        Command::Trigger(args) => crate::trigger_cli::run(&args).await,
        Command::Notification(args) => crate::notification_cli::run(&args).await,
        Command::Presence(args) => crate::presence_cli::run(&args).await,
        Command::Attention(args) => crate::attention_cli::run(&args).await,
        Command::Connection(args) => crate::connection_cli::run(&args).await,
        Command::Ask(args) => crate::notification_cli::run_ask(&args).await,
        Command::Report(args) => crate::notification_cli::run_report(&args).await,
        Command::Land(args) => crate::land_cli::run(&args).await,
        Command::Msg(args) => crate::msg_cli::run(&args).await,
        Command::Prs(args) => crate::prs_cli::run(&args).await,
        Command::ApproveHook(args) => crate::approve_hook::run(&args).await,
        Command::ForumPost => crate::panel::post_forum().await,
        Command::ForumStart(id) => {
            let result = crate::client::start_forum_session(&id).await?;
            println!(
                "{}",
                serde_json::to_string(&result).map_err(|e| e.to_string())?
            );
            Ok(0)
        }
        Command::ForumShow { id, location_only } => {
            let result = crate::client::read_forum_post(&id, location_only).await?;
            println!(
                "{}",
                serde_json::to_string(&result).map_err(|e| e.to_string())?
            );
            Ok(0)
        }
        Command::Guide => {
            print!("{}", crate::embedded_text::guide()?);
            Ok(0)
        }
        Command::Routing(args) => crate::mission::routing(&args).await,
        Command::Mission(args) => crate::mission::run(&args).await,
        Command::Help => {
            println!("{}", crate::embedded_text::help()?);
            Ok(0)
        }
        Command::Version => {
            println!("vapor {VERSION}");
            Ok(0)
        }
        Command::Telemetry(args) => crate::telemetry::run(&args),
        Command::Completions(crate::completions::Action::Generate(shell)) => {
            print!("{}", crate::embedded_text::completion(shell)?);
            Ok(0)
        }
        Command::Completions(crate::completions::Action::Help) => {
            println!("{}", crate::completions::help_text());
            Ok(0)
        }
        Command::Tui {
            override_graphics,
            first_run,
        } => {
            use std::io::IsTerminal;
            let _release = crate::update_cli::hold_release();
            let client = VaporClient::from_env()?;
            let daemon_label =
                env::var(DAEMON_URL_ENV).unwrap_or_else(|_| DEFAULT_DAEMON_URL.to_string());
            let rex_env = RexEnv::detect();
            let rex_summary = if rex_env.is_inside_rex() {
                format!(
                    "rex: {}",
                    rex_env
                        .server
                        .as_deref()
                        .or(rex_env.session.as_deref())
                        .unwrap_or("active")
                )
            } else {
                "rex: standalone".to_string()
            };

            // Do not open this person's app library from a paired host or a session.
            let personal = personal_workspace();
            // spec[impl onboarding.commands.never-delayed]
            let first_run = first_run
                && std::io::stdin().is_terminal()
                && std::io::stdout().is_terminal()
                && crate::onboarding::eligible(&client, personal, &daemon_label);
            let mut feed = client.surface_feed().await;
            let initial_snapshot = if feed.is_some() || first_run {
                Default::default()
            } else {
                client.snapshot().await?
            };
            let offer_opencode = personal
                && daemon_label.trim_end_matches('/') == DEFAULT_DAEMON_URL
                && opencode::available();
            let config = TuiConfig {
                first_run: first_run.then_some(crate::onboarding::request),
                space_transport: Some(crate::client::spaces::exchange),
                local_apps: tui_apps_path(&daemon_label, personal, vapor_os::paths::data_dir()),
                initial_snapshot,
                override_graphics,
                rex_summary,
                rex_focus_available: client.endpoint().is_some_and(|ep| ep.is_local()),
                daemon_label,
                ..TuiConfig::default()
            };

            let manual_missions = mission_panel::can_create(&client, personal);
            let handle = tokio::runtime::Handle::current();
            let running = tokio::task::spawn_blocking(move || {
                let status = std::cell::Cell::new(if feed.is_some() {
                    FeedStatus::Active
                } else {
                    FeedStatus::Unavailable
                });
                let feed = std::cell::RefCell::new(feed.take());
                let reads = std::cell::RefCell::new(crate::terminal_reads::TerminalReads::default());
                let mut have_snapshot = feed.borrow().is_none() && !first_run;
                let mut refresh_after_setup = first_run;
                let inputs = std::cell::RefCell::new(conversation::Requests::default());
                if manual_missions {
                    inputs.borrow_mut().discover_kept(&handle);
                }
                let mission_panel = std::cell::RefCell::new(mission_panel::MissionPanel::new());
                let work = std::cell::RefCell::new(work_list::Reader::default());
                let rex_panel = std::cell::RefCell::new(crate::rex_panel::RexPanel::default());
                let marks = std::cell::RefCell::new(session_marks::SessionMarks::new(manual_missions));
                let summary_panel =
                    std::cell::RefCell::new(crate::summary_panel::SummaryPanel::new());
                let slot_host = env::var("VAPOR_HOST_ID").ok().filter(|s| !s.is_empty());
                let mut child = None;
                let result = run_tui_with_chooser(
                    config,
                    offer_opencode.then_some(|| {
                        child = handle.block_on(opencode::prepare_tui());
                        child.is_some()
                    }),
                    |action, state| match action {
                        _ if status.get() == FeedStatus::Denied => {}
                        Some(action @ (TuiAction::NextMissions | TuiAction::PreviousMissions))
                            if state.showing_sessions() => {
                                if manual_missions {
                                    let next = action == TuiAction::NextMissions;
                                    work.borrow_mut().start(state, &client, &handle, Some(next));
                                }
                            }
                        Some(
                            action @ (TuiAction::LoadMissions
                            | TuiAction::MissionHistory { .. }
                            | TuiAction::NextMissions
                            | TuiAction::PreviousMissions
                            | TuiAction::SetupMission
                            | TuiAction::PrepareMission
                            | TuiAction::CreateMission
                            | TuiAction::MissionControl { .. }),
                        ) => {
                            work.borrow_mut().cancel();
                            mission_panel
                                .borrow_mut()
                                .start(action, state, &client, &handle);
                        }
                        Some(TuiAction::ProbeNow) => reads.borrow_mut().probe(state, &client, &handle, status.get()),
                        Some(TuiAction::OpenResetUrl(url)) => {
                            reads.borrow_mut().open_link(state, &handle, RexLink::Reset(url));
                        }
                        Some(TuiAction::ReadChapters) => {
                            summary_panel.borrow_mut().read_chapters(state, &handle);
                        }
                        Some(TuiAction::OpenInRex(task)) => {
                            rex_panel.borrow_mut().focus(task, &client, &handle);
                        }
                        Some(TuiAction::SessionMark(request)) => {
                            marks.borrow_mut().start(request, state, &handle);
                        }
                        Some(TuiAction::LoadVisuals(ref visible) | TuiAction::LoadSummaries(ref visible)) => {
                            let mut panel = summary_panel.borrow_mut();
                            panel.start(state, visible, &handle);
                            // One host per batch. Keep the draft transform request
                            // even when no sessions are visible in the composer.
                            let host = slot_host.as_deref().or_else(|| {
                                visible
                                    .first_host()
                                    .map(|first| panel.local_host().unwrap_or(first))
                            });
                            let periodic = matches!(action, Some(TuiAction::LoadVisuals(_)));
                            if periodic && personal && status.get() == FeedStatus::Active
                                && let Some(local) = panel.local_host()
                            {
                                reads.borrow_mut().activity(state, local, &handle);
                            }
                            reads.borrow_mut().visuals(state, &client, &handle, host, visible.ids_for(host), periodic);
                        }
                        Some(TuiAction::LoadIcons(shas)) => {
                            reads.borrow_mut().icons(state, &client, &handle, shas);
                        }
                        Some(TuiAction::LoadForum) => {
                            let target = Destination::forum(state);
                            reads.borrow_mut().open(target, state, &client, &handle);
                        }
                        Some(TuiAction::LoadPlugins) => {
                            let host = slot_host.clone().or_else(|| state.selected_task()
                                .and_then(|task| task.host_id.as_ref().map(|h| h.0.clone())));
                            let target = Destination::catalog(state, host);
                            reads.borrow_mut().open(target, state, &client, &handle);
                        }
                        Some(TuiAction::OpenWorkspacePage(page)) => {
                            let target = Destination::page(state, page);
                            reads.borrow_mut().open(target, state, &client, &handle);
                        }
                        Some(TuiAction::ReadOriginal(request)) => {
                            inputs.borrow_mut().original(request, &handle);
                        }
                        Some(TuiAction::ReadAttachment { request, save }) => {
                            inputs.borrow_mut().media(request, save, &handle);
                        }
                        Some(TuiAction::OpenPanelDocs) => {
                            let url="https://github.com/vaportown/vapor-spec/blob/main/FIELD.md#apps-in-the-shared-panel";
                            reads.borrow_mut().open_link(state, &handle, RexLink::AppDocs(url));
                        }
                        Some(TuiAction::MissionEdit(request)) => {
                            inputs.borrow_mut().edit(request,&client,&handle);
                        }
                        Some(TuiAction::MissionChat(question)) => {
                            inputs.borrow_mut().chat(question,&client,&handle);
                        }
                        Some(TuiAction::Kept(request)) => {
                            inputs.borrow_mut().kept(request,&handle);
                        }
                        Some(TuiAction::SessionInput(request)) => {
                            inputs.borrow_mut().start(request, state, &handle);
                        }
                        Some(TuiAction::Dispatch(prompt)) => {
                            rex_panel
                                .borrow_mut()
                                .dispatch(state, prompt, &client, &handle);
                        }
                        None => {
                            if manual_missions {
                                work.borrow_mut().start(state, &client, &handle, None);
                            }
                            if status.get() == FeedStatus::Active {
                                // The helper may have read the pool before setup added harnesses.
                                if std::mem::take(&mut refresh_after_setup)
                                    && let Some(session) = &mut *feed.borrow_mut()
                                {
                                    session.after_mutation();
                                }
                            } else {
                                reads.borrow_mut().refresh(state, &client, &handle, std::mem::take(&mut have_snapshot));
                            }
                        }
                    },
                    |state| {
                        if status.get() != FeedStatus::Denied {
                            if manual_missions {
                                state.enable_manual_missions();
                            }
                            mission_panel.borrow_mut().collect(state, &client, &handle);
                        }
                        if status.get() == FeedStatus::Active
                            && let Some(session) = &mut *feed.borrow_mut()
                        {
                            status.set(session.drain(state, &client));
                        }
                        if reads.borrow_mut().collect(state, &client, &handle, status.get())
                            && let Some(session) = &mut *feed.borrow_mut()
                        {
                            session.after_mutation();
                        }
                        state.enable_session_input(
                            manual_missions && status.get() != FeedStatus::Denied,
                        );
                        inputs.borrow_mut().collect(state);
                        work.borrow_mut().collect(state, status.get() == FeedStatus::Denied);
                        inputs.borrow_mut().refresh_tabs(state,manual_missions && status.get()!=FeedStatus::Denied,&client,&handle);
                        if status.get() == FeedStatus::Denied {
                            state.set_session_slots(None, &[], Default::default());
                        }
                        let marks_changed = marks.borrow_mut()
                            .collect(state, status.get() != FeedStatus::Denied, &handle);
                        if rex_panel
                            .borrow_mut()
                            .collect(state, status.get() != FeedStatus::Denied)
                            || marks_changed
                        {
                            let mut reads = reads.borrow_mut();
                            reads.after_launch();
                            if status.get() == FeedStatus::Unavailable {
                                reads.refresh(state, &client, &handle, false);
                            } else if let Some(session) = &mut *feed.borrow_mut() {
                                session.after_mutation();
                            }
                        }
                        summary_panel
                            .borrow_mut()
                            .collect(state, status.get() != FeedStatus::Denied, &handle);
                    },
                    || {
                        if status.get() != FeedStatus::Active {
                            return None;
                        }
                        feed.borrow().as_ref().map(|session| session.ready())
                    },
                );
                if let Some(session) = feed.into_inner() {
                    handle.block_on(session.stop());
                }
                result.map(|_| child).map_err(|e| format!("TUI failed: {e}"))
            })
            .await
            .map_err(|e| format!("TUI task panicked: {e}"))??;

            opencode::finish(running).await
        }
        Command::RexStatus => {
            println!("{}", rex_status_summary());
            println!("Session recovery: {}", crate::rex::recovery::status());
            Ok(0)
        }
        Command::RexArrange => crate::rex::arrange().await,
        Command::RexRecovery(mode) => {
            crate::rex::recovery::configure(mode)?;
            Ok(0)
        }
        Command::RexRestore(id) => {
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
                    "No harnesses in the pool. Run `vapor harness add` or `vapor harness import`."
                );
                return Ok(0);
            }
            println!("{}", harness_table_header());
            for acc in &snap.accounts {
                let state = format_readiness(&acc.readiness);
                let note = harness_notes(acc, snap.generated_at_secs);
                println!(
                    "{:<24} {:<12} {:<20} {:<10} {:<8} {}{note}",
                    acc.id.0,
                    acc.provider.as_str(),
                    acc.display_name(),
                    state,
                    acc.active_sessions,
                    acc.config_dir.as_deref().unwrap_or("-")
                );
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
            let resolved_id = match id {
                Some(explicit) => AccountId(explicit),
                None => vapor_providers::import::default_harness_id(
                    provider,
                    email.as_deref().unwrap_or(&label),
                )
                .ok_or("Pass a valid email or specify --id.")?,
            };
            let mut record = AccountRecord {
                facets: Default::default(),
                id: resolved_id,
                label,
                provider,
                host_id: None,
                pinned_host: host.map(HostId),
                config_dir,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: matches!(provider, ProviderKind::Claude | ProviderKind::Codex),
            };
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
                                && vapor_proto::ExclusiveSlotMeta::from_record(acc).is_none_or(
                                    |m| m.state == vapor_proto::ExclusiveSlotState::Active,
                                )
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
            let stored = if automatic {
                client.add_harness(&record).await?
            } else {
                client.upsert_account(&record).await?
            };
            println!(
                "Added harness `{}` ({}, label: {})",
                stored.id.0,
                stored.provider.as_str(),
                stored.label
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
            let h = &report.pool_horizon;
            let pressure_label = match h.pressure {
                vapor_proto::FuelPressureBand::Abundant => "abundant",
                vapor_proto::FuelPressureBand::Conserving => "conserving",
                vapor_proto::FuelPressureBand::ProtectedReserve => "protected reserve",
            };
            println!(
                "Pool fuel horizon: {pressure_label} (ready: {}, parked: {}, last standing: {}, missions admitted: {})",
                h.active_ready_count,
                h.parked_available_count,
                if h.last_standing_harness { "yes" } else { "no" },
                if h.missions_admitted { "yes" } else { "no" },
            );
            println!(
                "  Remaining: {:.1} fuel · Scheduled Missions: {:.1} fuel · Interactive reserve: {:.1} fuel",
                h.estimated_pool_remaining_microfuel as f64 / 1e6,
                h.committed_mission_demand_microfuel as f64 / 1e6,
                h.interactive_reserve_microfuel as f64 / 1e6,
            );
            println!("  {}", h.reason);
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
            let client = VaporClient::from_env()?;
            println!("Switching exclusive login slot to `{account_id}` via Vapor Browser...");
            let resp = client.activate_slot(&AccountId(account_id)).await?;
            if resp.switched {
                match (&resp.previous_account_id, &resp.email) {
                    (Some(prev), Some(email)) => println!(
                        "Switched from `{}` to `{}` ({email}).",
                        prev.0, resp.account_id.0
                    ),
                    (None, Some(email)) => {
                        println!("Activated `{}` ({email}).", resp.account_id.0);
                    }
                    _ => println!("Activated `{}`.", resp.account_id.0),
                }
                return Ok(0);
            }
            Err(resp
                .reason
                .unwrap_or_else(|| "The harness switch did not complete.".into()))
        }
        Command::PoolImport => {
            let client = VaporClient::from_env()?;
            let resp = client.import_accounts().await?;
            if resp.imported.is_empty() && resp.skipped.is_empty() && resp.inventory.is_empty() {
                println!(
                    "No local sign-ins found. Sign in with Claude Code, Codex, or Antigravity on this machine, then run `vapor harness import` again."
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
                        name,
                        row.provider.as_str(),
                        import_outcome(row)
                    );
                }
                return Ok(0);
            }
            for stored in &resp.imported {
                println!(
                    "Imported `{}` ({}) -> {}",
                    stored.id.0,
                    stored.provider.as_str(),
                    stored.config_dir.as_deref().unwrap_or("-")
                );
            }
            for skipped in &resp.skipped {
                println!("Skipped  `{}` (already enrolled)", skipped.0);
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
        Command::PoolHold {
            account_id,
            reason,
            until,
        } => {
            let client = VaporClient::from_env()?;
            let updated = client
                .hold_account_until(&AccountId(account_id), reason.as_deref(), until)
                .await?;
            match &updated.readiness {
                AccountReadiness::Held { reason } => {
                    println!("Held `{}` ({reason})", updated.id.0);
                }
                AccountReadiness::Limited {
                    resets_at_secs: Some(at),
                    reason,
                } => println!(
                    "Held `{}` ({reason}) until Unix time {at}; routing resumes then by itself",
                    updated.id.0
                ),
                _ => println!("Held `{}`", updated.id.0),
            }
            Ok(0)
        }
        Command::PoolUnhold { account_id } => {
            let client = VaporClient::from_env()?;
            let updated = client.unhold_account(&AccountId(account_id)).await?;
            println!(
                "Unheld `{}` (state: {})",
                updated.id.0,
                format_readiness(&updated.readiness)
            );
            Ok(0)
        }
        Command::PoolRm { account_id, force } => {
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
        Command::Login { url } => login_cloud(url.as_deref()).await,
        Command::Logout => logout_cloud().await,
        Command::CloudStatus => cloud_status().await,
        Command::CloudLink => link_cloud_from_stdin().await,
        Command::CloudUnlink => unlink_cloud_from_stdin(),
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
                .filter(|a| matches!(a.readiness, AccountReadiness::Ready))
                .count();
            println!("Pool mode:      {mode}");
            println!(
                "Harnesses:      {} total ({ready_count} ready)",
                snap.accounts.len()
            );
            println!("Active leases:  {}", snap.leases.len());
            for account in &snap.accounts {
                let note = harness_notes(account, snap.generated_at_secs);
                println!(
                    "  {} · {}{note}",
                    account.display_name(),
                    vapor_tui::ui::account_runway(account)
                );
            }
            Ok(0)
        }
        Command::PoolClaimReset { account_id } => {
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
                println!("Reason:    {reason}");
            }
            if let Some(url) = &resp.claim_url {
                println!("Claim URL: {url}");
            }
            Ok(0)
        }
        Command::PoolRenew { account_id } => {
            let client = VaporClient::from_env()?;
            println!("Renewing the Claude Code sign-in for `{account_id}` in Vapor Browser...");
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
            println!(
                "{}",
                serde_json::to_string_pretty(&response).map_err(|e| e.to_string())?
            );
            Ok(0)
        }
        Command::IndexMedia { path, project } => {
            let response = VaporClient::from_env()?
                .index_media(&path, project.as_deref())
                .await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&response).map_err(|e| e.to_string())?
            );
            Ok(0)
        }
        Command::PluginRegistry(action, selector) => {
            let result = VaporClient::from_env()?
                .registry(&action, selector.as_ref())
                .await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
            );
            Ok(0)
        }
        Command::PluginLs => {
            let client = VaporClient::from_env()?;
            let daemon_healthy = client.health().await.unwrap_or(false);
            let plugins = if daemon_healthy {
                client.list_plugins().await?
            } else {
                let home = env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                offline_plugin_list(&home)
            };

            if plugins.is_empty() {
                println!(
                    "No plugins found. Add manifests under ~/.config/vapor/plugins/<name>/plugin.toml."
                );
                return Ok(0);
            }
            println!("{}", plugin_table_header());
            for p in &plugins {
                let events = if p.events.is_empty() {
                    "-".to_string()
                } else {
                    p.events.join(",")
                };
                let caps = if p.capabilities.is_empty() {
                    "-".to_string()
                } else {
                    p.capabilities.join(",")
                };
                // A built-in that is listed as off has handed its job to a plugin.
                let enabled = match (p.enabled, p.builtin) {
                    (true, _) => "yes",
                    (false, true) => "replaced",
                    (false, false) => "no",
                };
                println!(
                    "{:<24} {:<8} {:<9} {:<28} {caps}",
                    p.name, p.mode, enabled, events
                );
                if let Some(err) = &p.last_error {
                    println!("  last run failed: {err}");
                }
            }
            Ok(0)
        }
        Command::PluginReload => {
            let client = VaporClient::from_env()?;
            let plugins = client.reload_plugins().await?;
            let loaded = plugins.iter().filter(|p| !p.builtin).count();
            println!("Reloaded: {loaded} plugin(s). Run `vapor plugin ls` to see them.");
            Ok(0)
        }
        Command::PluginBundle(args) => {
            let host = env::current_exe()
                .map_err(|e| e.to_string())?
                .with_file_name("vapor-plugin-host");
            Ok(tokio::process::Command::new(host)
                .args(args)
                .status()
                .await
                .map_err(|e| e.to_string())?
                .code()
                .unwrap_or(1))
        }
        Command::PluginEject {
            builtin,
            force,
            dir,
        } => {
            let files = plugin_scaffold::eject_files(&builtin)?;
            let plugins_dir = dir.unwrap_or_else(default_plugins_dir);
            let written = plugin_scaffold::write_plugin(&plugins_dir, &builtin, &files, force)?;
            println!("Wrote {}", written.display());
            for file in &files {
                println!("  {}", file.name);
            }
            println!("Edits to the local plugin take effect on the next invocation.");
            reload_after_scaffold().await;
            Ok(0)
        }
        Command::PluginNew {
            name,
            scaffold,
            force,
            dir,
        } => {
            let files = plugin_scaffold::new_plugin_files(&name, &scaffold);
            let plugins_dir = dir.unwrap_or_else(default_plugins_dir);
            let written = plugin_scaffold::write_plugin(&plugins_dir, &name, &files, force)?;
            println!("Wrote {}", written.display());
            for file in &files {
                println!("  {}", file.name);
            }
            println!(
                "Edit run.sh, then check it with `vapor plugin ls` and `vapor plugin test {name}`."
            );
            reload_after_scaffold().await;
            Ok(0)
        }
        Command::PluginTest { name } => {
            let client = VaporClient::from_env()?;
            let output = client.test_plugin(&name).await?;
            println!("{output}");
            Ok(0)
        }
        Command::RoutedDispatch {
            mut request,
            person_prompt,
            prompt_stdin,
            json,
        } => {
            use std::io::Read;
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
            crate::client::dispatch_with_route(&request, json, person_prompt).await
        }
        Command::Dispatch {
            project,
            cwd,
            provider,
            host_id,
            prompt,
        } => {
            let client = VaporClient::from_env()?;
            let req = DispatchRequest {
                prompt,
                project,
                cwd,
                provider,
                host_id,
            };
            let resp = client.dispatch_task(&req).await?;
            let task = resp.task;
            let window = task.rex_window.as_deref().unwrap_or("-");
            let block = task.rex_block.as_deref().unwrap_or("-");
            println!(
                "Dispatched `{}` -> {} / {} / {} ({})",
                task.id, task.project, window, block, task.title
            );
            Ok(0)
        }
        Command::SessionResume { ids, all } => {
            const SESSION_ID: &str = "This command resumes Claude conversations. Only lost sessions accept a Vapor session ID.";
            const CODEX: &str = "For Codex, exit the client first. Run `codex resume <conversation-id>` in the original Codex profile with the ID from Codex.";
            let client = VaporClient::from_env()?;
            // The local host checks each named session on the resume request.
            // Keep the surface read for discovery and for remote endpoints.
            let local = client.endpoint().is_some_and(|ep| ep.is_local());
            let lost: Vec<_> = if local && !ids.is_empty() {
                Vec::new()
            } else {
                client
                    .list_tasks()
                    .await
                    .map_err(|err| format!("{err}\n{SESSION_ID}\n{CODEX}"))?
                    .into_iter()
                    .filter(|t| t.resumable_conversation().is_some())
                    .collect()
            };
            if ids.is_empty() && !all {
                if lost.is_empty() {
                    println!("No lost Claude sessions to resume.\n{CODEX}");
                    return Ok(0);
                }
                println!("{}", session_table_header());
                for t in &lost {
                    println!(
                        "{:<20} {:<10} {:<14} {:<10} {:<24} {}",
                        t.id,
                        format_task_state(t.state),
                        t.project,
                        t.provider.as_str(),
                        t.title,
                        t.headline
                    );
                }
                println!(
                    "\nResume one lost Claude session with `vapor sessions resume <session-id>`, or all with `--all`.\n{CODEX}"
                );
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
                    Ok(task) => println!("Resumed `{id}` as `{}` ({})", task.id, task.title),
                    Err(err) => {
                        failed += 1;
                        eprintln!("vapor: {err}");
                    }
                }
            }
            if failed > 0 && !all {
                eprintln!("{SESSION_ID}\n{CODEX}");
            }
            Ok(i32::from(failed > 0))
        }
        Command::Tasks => work_list::print(&VaporClient::from_env()?).await,
        Command::DescribeFact | Command::LocalFacts => {
            let value = if cmd == Command::DescribeFact {
                crate::host_facts::catalog()
            } else {
                crate::host_facts::observe()
            };
            println!("{value}");
            Ok(0)
        }
        Command::Health(request) => request.run(),
        Command::HostHealth => crate::host_health::run(),
        Command::HostHealthRecord(recording) => recording.run(),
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
        Command::ModelWrapper { provider, task_id } => {
            run_session_command(
                provider,
                Some(task_id),
                Vec::new(),
                SessionLaunch::SelectedModel,
            )
            .await
        }
    }
}

#[derive(PartialEq, Eq)]
enum SessionLaunch {
    Provider,
    SelectedModel,
    NativeResume,
    Rex(Box<vapor_providers::rex_recovery::Checkpoint>),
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
    let handover = match crate::swap::handover::inherited() {
        Some(Ok(handed)) => Some(handed),
        Some(Err(err)) => {
            crate::host_tty::reset_lost_handover();
            return Err(err);
        }
        None => None,
    };
    let _terminal = handover
        .as_ref()
        .map(|handed| crate::host_tty::hold_handed(&handed.host));
    let _release = crate::update_cli::hold_release();
    let client = if matches!(launch, SessionLaunch::Rex(_)) {
        VaporClient::local_from_env()?
    } else {
        VaporClient::from_env()?
    };
    let spawned = Arc::new(AtomicBool::new(false));
    let result = run_provider(
        client.clone(),
        provider,
        task_id.as_deref(),
        extra_args,
        Arc::clone(&spawned),
        launch,
        handover,
    )
    .await;
    if result.is_err()
        && !spawned.load(Ordering::Relaxed)
        && let Some(id) = task_id
            .as_deref()
            .filter(|id| !crate::mission::is_run_id(id))
        && let Err(error) = client.task_launch_failed(id).await
    {
        eprintln!("vapor: could not report the launch failure: {error}");
    }
    result
}

async fn run_provider(
    client: VaporClient,
    provider: ProviderKind,
    task_id: Option<&str>,
    mut extra_args: Vec<String>,
    spawned: Arc<AtomicBool>,
    launch: SessionLaunch,
    handover: Option<crate::swap::handover::Handover>,
) -> Result<i32, String> {
    let handle = tokio::runtime::Handle::current();
    let autopilot = extract_autopilot_flags(&mut extra_args, |name| env::var(name).ok())?;
    let mut handover = handover;
    if handover.is_some() && (task_id.is_some() || launch != SessionLaunch::Provider) {
        return Err("A dispatched session cannot be handed over.".into());
    }

    let cwd = env::current_dir().map_err(|e| format!("Resolve session directory: {e}"))?;
    let rex_env = RexEnv::detect();
    let mut config = RunnerConfig::new(provider, cwd.to_string_lossy().into_owned());
    // spec[ref session.rotation.at-limit] A bare client command selects the first
    // provider. Tasks and Mission passes carry their own routing instructions.
    config.pin_initial_provider = task_id.is_none();
    let mut native_resume = false;
    let mut recoverable = task_id.is_none();
    let mission_run =
        task_id.filter(|id| launch == SessionLaunch::Provider && crate::mission::is_run_id(id));
    if let Some(run) = mission_run {
        use vapor_proto::missions::MissionLaunchContext;
        let (prompt, class, path, spare) =
            match crate::mission_checkpoint::launch_context(&client, run).await? {
                MissionLaunchContext::Ordinary(context) => context,
                MissionLaunchContext::Private { private_mailbox_v1 } => {
                    config.private_mailbox = true;
                    private_mailbox_v1
                }
            };
        if !extra_args.is_empty() || cwd.canonicalize().ok().as_ref() != Some(&path) {
            crate::mission_checkpoint::wrapper_finished(run, false)?;
            return Err(
                "The launch directory or provider arguments differ from the admitted Mission pass."
                    .into(),
            );
        }
        config.launch_orders = match client.launch_orders(run, false).await {
            Ok(orders) => orders,
            Err(err) => {
                crate::mission_checkpoint::wrapper_finished(run, false)?;
                return Err(err);
            }
        };
        config.mission_class = Some(class);
        config.spare_capacity = spare;
        config.session_id = vapor_proto::SessionId(run.to_owned());
        config.mission_run_id = Some(run.to_owned());
        config.initial_prompt = Some(prompt);
    } else if let Some(tid) = task_id {
        let task = client.get_task(tid).await?;
        recoverable = !task.facets.contains_key("vapor.trigger")
            && !task.facets.contains_key("vapor.mission");
        config.pin_initial_provider =
            task.facets.get("vapor.initial_provider") == Some(&serde_json::Value::Bool(true));
        config.native_auto_review =
            task.facets.get("vapor.native_auto_review") != Some(&serde_json::Value::Bool(false));
        if launch == SessionLaunch::SelectedModel
            && (task.provider != provider
                || task
                    .facets
                    .get("vapor.routing")
                    .and_then(|route| route.get("choice"))
                    .is_none())
        {
            return Err("The selected model could not be confirmed for this task.".into());
        }
        if let Some(routing) = task.facets.get("vapor.routing").filter(|routing| {
            ["work_class", "choice", "family_order"]
                .iter()
                .any(|key| routing.get(key).is_some())
        }) {
            let class: vapor_proto::missions::WorkClass = serde_json::from_value(
                routing
                    .get("work_class")
                    .cloned()
                    .ok_or("Missing dispatched work class")?,
            )
            .map_err(|_| "Unknown work class in dispatched session")?;
            if routing.get("choice").is_some() || routing.get("family_order").is_some() {
                config.launch_orders = Some(vapor_core::mission_routing::admitted_choice(
                    routing, class,
                )?);
            } else if task.facets.contains_key("vapor.settings") {
                config.launch_orders = client.launch_orders(tid, true).await?;
            }
            config.mission_class = Some(class);
        }
        if launch == SessionLaunch::NativeResume && !task.resumes_native_conversation() {
            return Err("This task does not name a native Claude resume.".into());
        }
        match resume_from(&task)? {
            Some(_) if provider != ProviderKind::Claude => {
                return Err("A native Claude resume requires the Claude provider.".into());
            }
            Some(resume) => {
                // Resuming keeps the conversation on Claude, whichever account leases.
                config.allow_cross_provider = false;
                config.resume = Some(resume);
            }
            None => config.initial_prompt = Some(task.prompt),
        }
    }
    let cwd = cwd.to_string_lossy().into_owned();
    // A session opened to resume a native session resumes that one: arguments that name
    // or start another would leave it unclear which, so they are refused.
    if let Some(resume) = &config.resume
        && let Some(option) = names_a_session(&extra_args)
    {
        return Err(format!(
            "This session resumes Claude session {}, so its arguments cannot use `{option}`. \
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
        client
            .attach_task(
                id,
                &AttachTaskRequest {
                    pid: std::process::id(),
                    host_id: host_id.clone(),
                    session_id: config.session_id.clone(),
                    account_id: resume.account.clone(),
                    rex_block: rex_env.block.clone(),
                    native_session_id: Some(resume.id.clone()),
                },
            )
            .await?;
        native_resume = true;
    }
    config.extra_args = extra_args;
    if let Some(handed) = &mut handover {
        config.session_id = handed.session_id.clone();
        client.adopt_report_carry(std::mem::take(&mut handed.reports));
    }
    // Rex answers the provider's status-protocol query itself; elsewhere vapor does,
    // so the provider still reports working / blocked / idle.
    config.answer_status_query = !rex_env.is_inside_rex();
    config.auto_approve_folder = autopilot.approve_folder;
    config.auto_continue = autopilot.continue_turns;
    config.auto_followup = autopilot.followup_turns;
    config.primer = autopilot.primer;
    let (mut approvals, problems) = crate::approvals::ApprovalSettings::load();
    for problem in problems {
        eprintln!("vapor: {problem}");
    }
    if let Some(mode) = autopilot.approvals {
        approvals.mode = mode;
    }
    let auto_review_scope = if mission_run.is_some() {
        LaunchAutoReviewScope::Mission {
            private_mailbox: config.private_mailbox,
        }
    } else if task_id.is_some() {
        LaunchAutoReviewScope::Task {
            opted_out: !config.native_auto_review,
        }
    } else {
        LaunchAutoReviewScope::Interactive
    };
    config.native_auto_review = resolve_native_auto_review(
        auto_review_scope,
        autopilot.approvals.is_some(),
        approvals.mode,
    );
    config.approvals = approvals;
    let (restore, resume_work) = if let SessionLaunch::Rex(item) = launch {
        crate::rex::recovery::apply(&mut config, &item)?;
        let may_continue = crate::rex::recovery::claim(&client, &mut config, &item).await?;
        (Some(item), may_continue)
    } else {
        (None, false)
    };

    // Everything the daemon is told goes out from one task, in the order it
    // happened, so a slow or absent daemon never holds up terminal output and a
    // registration sent after an account switch arrives after the switch.
    let event_client = client.clone();
    let inbox_session = config.session_id.0.clone();
    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<ToDaemon>();
    let input = Arc::new(std::sync::Mutex::new(InputPoll::default()));
    let settling = Arc::clone(&input);
    let (finish, mut receipt) = mission_run
        .map(|_| tokio::sync::oneshot::channel::<()>())
        .unzip();
    let event_sender = spawn_session_task(&handle, async move {
        while let Some(message) = event_rx.recv().await {
            match message {
                ToDaemon::Event(event, settled) => {
                    wait_for_wrapper(&event, &mut receipt).await;
                    let _ = event_client.emit_event(&event).await;
                    if let Some(settled) = settled {
                        let _ = settled.send(());
                    }
                }
                ToDaemon::Attach(task_id, request) => {
                    if let Err(err) = event_client.attach_task(&task_id, &request).await {
                        // The terminal is in raw mode: a bare newline would stair-step.
                        eprint!("vapor: warning: failed to attach session `{task_id}`: {err}\r\n");
                    }
                }
                // Best effort; the session runs either way.
                ToDaemon::Adopt(request) => {
                    let _ = event_client.adopt_session(&request).await;
                }
                // Best effort: a message the daemon never hears about is offered again,
                // and the session answers with the same outcome without typing it.
                ToDaemon::InboxSettled(id, outcome) => {
                    let _ = event_client
                        .settle_inbox(&inbox_session, &id, outcome)
                        .await;
                    if id.starts_with(vapor_proto::session_input::INBOX_REF) {
                        settling
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .finished(&id);
                    }
                }
            }
        }
    });
    let attach_task_id = task_id.map(str::to_owned);
    let limits = vapor_proto::session_approval::Limits {
        permissions: match config.approvals.mode {
            crate::approvals::ApprovalMode::Auto => {
                vapor_proto::session_approval::PermissionMode::Auto
            }
            crate::approvals::ApprovalMode::Review => {
                vapor_proto::session_approval::PermissionMode::Review
            }
            crate::approvals::ApprovalMode::Off => {
                vapor_proto::session_approval::PermissionMode::Off
            }
        },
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

    // Mission passes and remote daemons do not accept inbox messages.
    let inbox = has_inbox(mission_run, &client).then(|| {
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
        let record = task_id.map(str::to_owned);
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
            let input = Arc::clone(&input);
            let instance = instance.clone();
            let record = record.clone();
            async move {
                if let Some(epoch) = receiver.pending_reset() {
                    let outcome = client.reset_session_inbox(&session).await?;
                    receiver.complete_reset(epoch, outcome);
                    return Ok(None);
                }
                if !idle_now || receiver.current_reset_epoch() != claim_epoch {
                    return Ok(None);
                }
                let finish_claim = async |m: vapor_proto::InboxMessage| {
                    if receiver.current_reset_epoch() != claim_epoch {
                        let is_person = m.id.starts_with(vapor_proto::session_input::INBOX_REF);
                        let outcome = if is_person
                            || m.id.starts_with(vapor_proto::selection_effects::INBOX_REF)
                            || m.selection_binding.is_some()
                        {
                            crate::autopilot::INBOX_REFUSED
                        } else {
                            crate::autopilot::INBOX_STALE
                        };
                        let _ = client.settle_inbox(&session, &m.id, outcome).await;
                        return Ok(None);
                    }
                    Ok(Some((claim_epoch, m)))
                };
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
                    .claim_notice(&client, &session, claim_epoch, state, btw)
                    .await?;
                if let Some(mut m) = ordinary {
                    if m.id.starts_with(vapor_proto::selection_effects::INBOX_REF)
                        || m.id.starts_with(vapor_proto::session_input::INBOX_REF)
                    {
                        return Ok(None);
                    }
                    m.selection_binding = None;
                    return finish_claim(m).await;
                }
                if poll == InboxPoll::Timer
                    && state == vapor_proto::SessionDeliveryState::IdlePrompt
                    && let (Some(session_id), Some(binding)) = (record, seen.binding)
                {
                    let p = vapor_proto::selection_effects::SelectionPresence {
                        session_id,
                        binding,
                    };
                    if let Some(m) = client.receive_selection(&session, &p).await? {
                        return finish_claim(m).await;
                    }
                }
                Ok(None)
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
    // Says which installation this process runs on, so only a daemon on the same
    // machine watches its pid.
    let reset_client = client.clone();
    let reset_handle = handle.clone();
    let probe_client = client.clone();
    let probe_handle = handle.clone();
    let probe_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let probe_task_cb = Arc::clone(&probe_task);
    let token_client = client.clone();
    let token_session = config.session_id.0.clone();
    let reminder = config.mission_run_id.clone().filter(|_| config.auto_continue)
        .zip(approval_control.instance().map(str::to_owned))
        .map(|(run, instance)| {
            let client = client.clone();
            let runtime = handle.clone();
            crate::checkpoint_reminder::Reminder::new(move |after_ms,witness| {
                let (mut tx, rx) = tokio::sync::oneshot::channel();
                let client = client.clone();
                let request = vapor_proto::session_approval::CheckpointReminder {
                    run: run.clone(), instance: instance.clone(), after_ms, witness
                };
                spawn_session_task(&runtime, async move {
                    tokio::select! {
                        biased;
                        _ = tx.closed() => {},
                        verdict = client.checkpoint_reminder(request) => { let _ = tx.send(verdict); }
                    }
                });
                rx
            })
        });

    let local_host = client.endpoint().is_some_and(|ep| ep.is_local());
    let local_access = client
        .session_access_endpoint()
        .filter(|ep| {
            ep.is_local()
                && !ep.is_tls()
                && !config.private_mailbox
                && std::env::var_os(crate::swap::SESSION_ID_ENV).is_none()
        })
        .cloned();
    let outcome = tokio::task::spawn_blocking(move || {
        let register_id = attach_task_id.clone();
        let register = move |pid,
                             session_id: &vapor_proto::SessionId,
                             account_id: &AccountId,
                             provider: ProviderKind,
                             native: Option<&str>| {
            let message = if let Some(tid) = &register_id {
                ToDaemon::Attach(
                    tid.clone(),
                    AttachTaskRequest {
                        pid,
                        host_id: host_id.clone(),
                        session_id: session_id.clone(),
                        account_id: account_id.clone(),
                        rex_block: rex_env.block.clone(),
                        native_session_id: native.map(str::to_owned),
                    },
                )
            } else {
                ToDaemon::Adopt(AdoptSessionRequest {
                    native_session_id: native.map(str::to_owned),
                    pid,
                    host_id: host_id.clone(),
                    session_id: session_id.clone(),
                    account_id: account_id.clone(),
                    provider,
                    cwd: cwd.clone(),
                    rex_session: rex_env.session.clone(),
                    rex_block: rex_env.block.clone(),
                })
            };
            let _ = register_tx.send(message);
        };
        let first = register.clone();
        let reopening = restore.as_ref().map(|item| item.conversation.clone());
        // Only a session a person started here by hand moves to a newer release.
        let moves = attach_task_id.is_none()
            && restore.is_none()
            && config.mission_run_id.is_none()
            && env::var_os(crate::swap::SESSION_ID_ENV).is_none();
        let carry_client = client.clone();
        let mut runner = PtySessionRunner::new(config, client)
            .with_handover(handover)
            .with_rex_recovery(local_host && recoverable, restore, continuation)
            .with_development_health(attach_task_id.as_deref())
            .with_session_approval(approval_control)
            .with_checkpoint_reminder(reminder)
            .with_event_callback(move |event| {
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
                    );
                }
                let wait = match event {
                    vapor_proto::PoolEvent::SessionStarted { .. } if local_host => {
                        std::time::Duration::from_secs(3)
                    }
                    vapor_proto::PoolEvent::LimitHit {
                        resolved_by_reset: false,
                        ..
                    } => std::time::Duration::from_millis(100),
                    _ => {
                        let _ = event_tx.send(ToDaemon::Event(Box::new(event), None));
                        return;
                    }
                };
                let (sent, received) = std::sync::mpsc::sync_channel(1);
                if event_tx
                    .send(ToDaemon::Event(Box::new(event), Some(sent)))
                    .is_ok()
                {
                    let _ = received.recv_timeout(wait);
                }
            })
            .with_claim_reset_callback(move |account| {
                reset_handle
                    .block_on(reset_client.claim_reset(&account.id))
                    .ok()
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
            runner = runner.with_release_handover(Box::new(move || carry_client.report_carry()));
        }
        runner = runner.with_active_spawn_callback(
            move |pid, session_id, account_id, provider, native| {
                // The first registration names the wrapper. A successful Claude
                // launch also supplies a conversation ID. Always register again
                // after a handoff, which clears the host's PID.
                if spawned.swap(true, Ordering::Relaxed) || native.is_some() {
                    register(pid, session_id, account_id, provider, native);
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
    let recorded = mission_run.map(|run| {
        crate::mission_checkpoint::wrapper_finished(
            run,
            outcome.as_ref().is_ok_and(|s| s.exit_code == 0),
        )
    });
    if let Some(finish) = finish {
        let _ = finish.send(());
    }

    // Let pending lifecycle events reach the daemon even when the runner exits with an error.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), event_sender).await;
    recorded.transpose()?;
    Ok(outcome?.exit_code)
}

/// The conversation a session record launched to resume another names, when it is one.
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
        (Some(id), Some(account))
            if task.provider == ProviderKind::Claude && vapor_proto::is_conversation_id(id) =>
        {
            Ok(Some(crate::swap::ResumeConversation {
                id: id.to_owned(),
                account: vapor_proto::AccountId(account.to_owned()),
            }))
        }
        _ => Err(format!(
            "Session `{}` was opened to resume a Claude conversation it does not name",
            task.id
        )),
    }
}

/// The first option before `--` in a Claude command line that resumes, continues, forks or
/// names a native session.
fn names_a_session(args: &[String]) -> Option<&str> {
    args.iter()
        .take_while(|a| *a != "--")
        .map(|a| a.split_once('=').map_or(a.as_str(), |(name, _)| name))
        .find(|a| {
            matches!(
                *a,
                "--resume" | "-r" | "--continue" | "-c" | "--fork-session" | "--session-id"
            )
        })
}

// SessionEnded wakes Mission recovery. Let the wrapper finish publishing its
// receipt first. A failed write or cancellation must also release the event.
// The daemon checks the receipt itself before it settles the pass.
async fn wait_for_wrapper(
    event: &vapor_proto::PoolEvent,
    receipt: &mut Option<tokio::sync::oneshot::Receiver<()>>,
) {
    if matches!(event, vapor_proto::PoolEvent::SessionEnded { .. })
        && let Some(ready) = receipt.take()
    {
        let _ = ready.await;
    }
}

/// One thing a running session tells the daemon.
enum ToDaemon {
    Event(
        Box<vapor_proto::PoolEvent>,
        Option<std::sync::mpsc::SyncSender<()>>,
    ),
    /// This process now runs the dispatched task with this id.
    Attach(String, AttachTaskRequest),
    /// This process runs a session a person started by hand.
    Adopt(AdoptSessionRequest),
    /// What became of the inbox message with this id.
    InboxSettled(String, &'static str),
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

/// Whether this session asks the daemon for messages to type: not a Mission pass, and
/// only a daemon on this machine, which is the only kind that serves an inbox.
fn has_inbox(mission_run: Option<&str>, client: &VaporClient) -> bool {
    mission_run.is_none()
        && client
            .endpoint()
            .is_some_and(crate::client::DaemonEndpoint::is_local)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchAutoReviewScope {
    Interactive,
    Mission { private_mailbox: bool },
    Task { opted_out: bool },
}

/// Whether a launch enables the provider's native automatic permission review flags.
///
/// Private-mailbox Mission passes keep every permission decision with the person.
/// Non-Mission tasks that explicitly opted out via `vapor.native_auto_review = false`
/// stay off unless the caller overrides `--approvals`.
fn resolve_native_auto_review(
    scope: LaunchAutoReviewScope,
    approvals_override: bool,
    mode: crate::approvals::ApprovalMode,
) -> bool {
    let permitted = match scope {
        LaunchAutoReviewScope::Interactive => true,
        LaunchAutoReviewScope::Mission { private_mailbox } => !private_mailbox,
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

fn harness_notes(account: &AccountRecord, now: u64) -> String {
    let mut notes = Vec::new();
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
    notes.extend(sign_in_note(account, now));
    if notes.is_empty() {
        String::new()
    } else {
        format!("  ({})", notes.join(" · "))
    }
}

/// Column names of `vapor sessions`.
fn session_table_header() -> String {
    format!(
        "{:<20} {:<10} {:<14} {:<10} {:<24} HEADLINE",
        "ID", "STATE", "PROJECT", "PROVIDER", "TITLE"
    )
}

/// Column names of `vapor plugin ls`.
fn plugin_table_header() -> String {
    format!(
        "{:<24} {:<8} {:<9} {:<28} CAPABILITIES",
        "NAME", "MODE", "ENABLED", "EVENTS"
    )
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
        AccountReadiness::Limited { .. } => "limited",
        AccountReadiness::Held { .. } => "held",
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

fn format_task_state(state: TaskState) -> &'static str {
    match state {
        TaskState::Launching => "launching",
        TaskState::Working => "working",
        TaskState::Waiting => "waiting",
        TaskState::Idle => "idle",
        TaskState::Exited => "exited",
        TaskState::Failed => "failed",
    }
}

/// `~/.config/vapor/plugins`, where the daemon looks for plugins unless told otherwise.
fn default_plugins_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("vapor")
        .join("plugins")
}

/// Has a running daemon pick a new plugin up at once. It would notice by itself within a
/// second or two, and a daemon that is not running reads the folder when it starts.
async fn reload_after_scaffold() {
    if let Ok(client) = VaporClient::from_env()
        && client.health().await.unwrap_or(false)
    {
        let _ = client.reload_plugins().await;
    }
}

fn offline_plugin_list(home: &Path) -> Vec<PluginInfo> {
    let local = scan_local_plugins(home);
    let namer_replaced = local
        .iter()
        .any(|p| p.enabled && p.mode == "hook" && p.capabilities.iter().any(|c| c == "name_task"));
    let mut all = Vec::with_capacity(local.len() + 1);
    all.push(PluginInfo {
        name: "builtin:session-namer".to_string(),
        mode: "builtin".to_string(),
        events: Vec::new(),
        capabilities: vec!["name_task".to_string()],
        command: Vec::new(),
        manifest_path: String::new(),
        enabled: !namer_replaced,
        builtin: true,
        last_error: None,
        last_run_secs: None,
    });
    all.extend(local);
    all
}

fn scan_local_plugins(home: &Path) -> Vec<PluginInfo> {
    let dir = home.join(".config").join("vapor").join("plugins");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.'))
        })
        .collect();
    subdirs.sort();

    let mut plugins = Vec::new();
    for subdir in subdirs {
        let toml_path = subdir.join("plugin.toml");
        if toml_path.is_file()
            && let Ok(raw) = fs::read_to_string(&toml_path)
            && let Some(info) = parse_local_plugin_toml(&raw, &toml_path)
        {
            plugins.push(info);
            continue;
        }
        let json_path = subdir.join("plugin.json");
        if json_path.is_file()
            && let Ok(raw) = fs::read_to_string(&json_path)
            && let Some(info) = parse_local_plugin_json(&raw, &json_path)
        {
            plugins.push(info);
        }
    }
    plugins
}

fn parse_local_plugin_json(raw: &str, manifest_path: &Path) -> Option<PluginInfo> {
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let name = val.get("name")?.as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let command = json_string_array(val.get("command")?);
    if command.is_empty() {
        return None;
    }
    let mode = val
        .get("mode")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("hook")
        .to_string();
    let events = val.get("events").map(json_string_array).unwrap_or_default();
    let capabilities = val
        .get("capabilities")
        .map(json_string_array)
        .unwrap_or_default();
    let enabled = val
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    Some(PluginInfo {
        name,
        mode,
        events,
        capabilities,
        command,
        manifest_path: manifest_path.display().to_string(),
        enabled,
        builtin: false,
        last_error: None,
        last_run_secs: None,
    })
}

fn json_string_array(val: &serde_json::Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_local_plugin_toml(raw: &str, manifest_path: &Path) -> Option<PluginInfo> {
    let mut name: Option<String> = None;
    let mut mode = "hook".to_string();
    let mut events = Vec::new();
    let mut capabilities = Vec::new();
    let mut command = Vec::new();
    let mut enabled = true;

    let lines: Vec<&str> = raw.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let line = strip_toml_comment(lines[idx]).trim();
        idx += 1;
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((k, v_start)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let mut value = v_start.trim().to_string();
        if value.starts_with('[') && !value.contains(']') {
            while idx < lines.len() {
                let next_part = strip_toml_comment(lines[idx]).trim();
                idx += 1;
                value.push(' ');
                value.push_str(next_part);
                if next_part.contains(']') {
                    break;
                }
            }
        }
        match key {
            "name" => name = parse_toml_string(&value),
            "mode" => {
                if let Some(m) = parse_toml_string(&value) {
                    mode = m;
                }
            }
            "enabled" => {
                if value == "true" {
                    enabled = true;
                } else if value == "false" {
                    enabled = false;
                }
            }
            "events" => events = parse_toml_string_array(&value),
            "capabilities" => capabilities = parse_toml_string_array(&value),
            "command" => command = parse_toml_string_array(&value),
            _ => {}
        }
    }

    let name = name.filter(|s| !s.trim().is_empty())?;
    if command.is_empty() {
        return None;
    }
    Some(PluginInfo {
        name,
        mode,
        events,
        capabilities,
        command,
        manifest_path: manifest_path.display().to_string(),
        enabled,
        builtin: false,
        last_error: None,
        last_run_secs: None,
    })
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_double && !in_single {
            return &line[..idx];
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        serde_json::from_str::<String>(trimmed).ok()
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        Some(trimmed[1..trimmed.len() - 1].to_string())
    } else {
        None
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            current.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
        } else if ch == ',' && !in_double && !in_single {
            if let Some(s) = parse_toml_string(&current) {
                items.push(s);
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    if let Some(s) = parse_toml_string(&current) {
        items.push(s);
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reviewed_sessions_profile_selects_the_scoped_reader() {
        let Command::SessionsView(args) = parse_args(
            [
                "sessions",
                "view",
                "open",
                "desk.json",
                "--layout",
                "table.json",
            ]
            .map(String::from),
        )
        .unwrap() else {
            panic!("expected scoped Sessions command")
        };
        assert_eq!(args, ["open", "desk.json", "--layout", "table.json"]);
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
        ] {
            assert_eq!(names_a_session(&line), Some(option), "{line:?}");
        }
        for line in [
            args(&[]),
            args(&["--model", "opus"]),
            args(&["--", "--resume", id]),
            args(&["--resume-later"]),
        ] {
            assert_eq!(names_a_session(&line), None, "{line:?}");
        }
    }

    #[tokio::test]
    async fn only_mission_exit_waits_for_the_wrapper_receipt() {
        use futures_util::FutureExt;
        use vapor_proto::{AccountId, PoolEvent, SessionId};
        let started = PoolEvent::SessionStarted {
            session_id: SessionId("session".into()),
            account_id: AccountId("account".into()),
            provider: ProviderKind::Claude,
            cwd: "/work".into(),
            started_at_secs: 0,
        };
        let ended = PoolEvent::SessionEnded {
            session_id: SessionId("session".into()),
            account_id: AccountId("account".into()),
            provider: ProviderKind::Claude,
            cwd: "/work".into(),
            exit_code: 1,
            transcript_path: None,
            duration_secs: 1,
        };
        assert!(wait_for_wrapper(&ended, &mut None).now_or_never().is_some());
        for cancelled in [false, true] {
            let (finish, rx) = tokio::sync::oneshot::channel();
            let mut receipt = Some(rx);
            assert!(
                wait_for_wrapper(&started, &mut receipt)
                    .now_or_never()
                    .is_some()
            );
            let mut exit = std::pin::pin!(wait_for_wrapper(&ended, &mut receipt));
            assert!(
                futures_util::poll!(&mut exit).is_pending(),
                "exit raced the receipt"
            );
            if cancelled {
                drop(finish);
            } else {
                finish.send(()).unwrap();
            }
            assert!(futures_util::poll!(&mut exit).is_ready());
        }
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
    fn only_a_session_with_a_daemon_on_this_machine_and_no_mission_has_an_inbox() {
        let local = VaporClient::new("http://127.0.0.1:7845", None).unwrap();
        let socket = VaporClient::new("unix:///tmp/vapord.sock", None).unwrap();
        let remote = VaporClient::new("https://relay.example.test", None).unwrap();
        let standalone = VaporClient::standalone(crate::client::LocalPoolStore::in_memory());
        assert!(has_inbox(None, &local));
        assert!(has_inbox(None, &socket));
        assert!(!has_inbox(None, &remote));
        assert!(!has_inbox(None, &standalone));
        let run = "mission-1234567890abcdef1234567890abcdef";
        assert!(!has_inbox(Some(run), &local));
        assert!(!has_inbox(Some(run), &socket));
    }

    #[test]
    fn rex_grid_accepts_only_the_local_pipe() {
        assert!(matches!(
            parse_args(vec_s(&["rex", "arrange", "--stdin"])),
            Ok(Command::RexArrange)
        ));
        for args in [
            &["rex", "arrange"][..],
            &["rex", "arrange", "--stdin", "extra"],
            &["rex", "arrange", "--host", "elsewhere"],
        ] {
            assert!(parse_args(vec_s(args)).is_err());
        }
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
            &["rex", "restore", "--help"],
            &["rex", "recovery", "off", "--continue"],
        ] {
            assert!(parse_args(vec_s(args)).is_err(), "{args:?}");
        }
    }

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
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
    fn only_the_personal_default_terminal_uses_the_local_apps_directory() {
        let data = Some(PathBuf::from("fixture"));
        assert_eq!(
            tui_apps_path(DEFAULT_DAEMON_URL, true, data.clone()),
            Some(Path::new("fixture").join("apps"))
        );
        assert_eq!(tui_apps_path(DEFAULT_DAEMON_URL, false, data.clone()), None);
        assert_eq!(tui_apps_path(DEFAULT_DAEMON_URL, true, None), None);
        for other in [
            "unix:///other",
            "https://example.org",
            "http://127.0.0.1:1932",
        ] {
            assert_eq!(tui_apps_path(other, true, data.clone()), None);
        }
    }

    #[test]
    // spec[verify onboarding.first-run.cli]
    // spec[verify onboarding.commands.never-delayed]
    fn only_bare_vapor_requests_first_run_setup() {
        let bare = parse_args(vec_s(&[])).unwrap();
        for command in [
            &["tui"][..],
            &["tui", "--graphics"],
            &["claude"],
            &["codex"],
            &["agy"],
            &["--version"],
        ] {
            assert_ne!(bare, parse_args(vec_s(command)).unwrap(), "{command:?}");
        }
    }

    #[test]
    fn parses_tui_commands() {
        assert_eq!(
            parse_args(vec_s(&["tui", "--directory"])).unwrap(),
            Command::Directory
        );
        for args in [
            ["tui", "--directory", ".."],
            ["tui", "--directory", "--no-graphics"],
            ["tui", "--graphics", "--directory"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err());
        }
        assert_eq!(
            parse_args(vec_s(&[])).unwrap(),
            Command::Tui {
                override_graphics: None,
                first_run: true,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["tui"])).unwrap(),
            Command::Tui {
                override_graphics: None,
                first_run: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["tui", "--no-graphics"])).unwrap(),
            Command::Tui {
                override_graphics: Some(false),
                first_run: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["tui", "--graphics"])).unwrap(),
            Command::Tui {
                override_graphics: Some(true),
                first_run: false,
            }
        );
        assert_eq!(
            parse_args(vec_s(&["tui", "--help"])).unwrap(),
            Command::Help
        );
        assert!(parse_args(vec_s(&["tui", "--unknown"])).is_err());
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
            "install",
            "setup",
            "status",
            "login",
            "logout",
            "models",
            "usage",
            "credits",
            "resolve",
            "--local",
            "--auto",
            "--help",
            "benchmarks",
        ] {
            assert!(matches!(
                parse_args(vec_s(&["opencode", action])),
                Ok(Command::OpenCode(_))
            ));
        }
        assert_eq!(
            parse_args(vec_s(&["opencode", "--model", "qwen/coder:free"])).unwrap(),
            Command::OpenCode(opencode::Action::Start(Some("qwen/coder:free".into())))
        );
        for args in [
            ["setup", "login"],
            ["setup", "auto"],
            ["setup", "credits"],
            ["setup", "local"],
            ["status", "--json"],
            ["benchmarks", "--json"],
            ["models", "--all"],
            ["--min-terminal-score", "57"],
            ["--choice", "light"],
            ["--choice", "frontier"],
            ["--choice", "standard"],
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
            vec!["benchmarks", "--open"],
            vec!["benchmarks", "--json", "help"],
            vec!["--all"],
            vec!["models", "--all", "--json"],
            vec!["models", "--all\n"],
            vec!["models", "--model", "example/pin"],
            vec!["--min-terminal-score", "+57"],
            vec!["--min-terminal-score", "57.5"],
            vec!["--min-terminal-score", "101"],
            vec!["--min-terminal-score", "57;true"],
            vec!["--min-terminal-score", "55", "--model", "x/y"],
            vec!["setup", "auto", "--min-terminal-score", "57\n"],
            vec!["setup", "local", "--min-terminal-score", "57"],
            vec!["--choice", "opus"],
            vec!["--auto", "other"],
            vec!["login", "--answer"],
            vec!["--model", "--auto"],
            vec!["--model", "a/b", "--auto"],
            vec!["--prompt", "hello"],
        ] {
            assert!(parse_args(vec_s(&[vec!["opencode"], args].concat())).is_err());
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
        assert_eq!(
            parse_args(vec_s(&["pool", "hold", "claude:work"])).unwrap(),
            Command::PoolHold {
                account_id: "claude:work".to_string(),
                reason: None,
                until: None,
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "pool",
                "hold",
                "claude:work",
                "--reason",
                "quota audit"
            ]))
            .unwrap(),
            Command::PoolHold {
                account_id: "claude:work".to_string(),
                reason: Some("quota audit".to_string()),
                until: None,
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "pool",
                "hold",
                "claude:work",
                "--until",
                "2026-12-14T23:00:00-04:00",
                "--reason",
                "weekly limit"
            ]))
            .unwrap(),
            Command::PoolHold {
                account_id: "claude:work".to_string(),
                reason: Some("weekly limit".to_string()),
                until: Some(1_797_303_600),
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "pool",
                "hold",
                "claude:work",
                "--until",
                "1797303600"
            ]))
            .unwrap(),
            Command::PoolHold {
                account_id: "claude:work".to_string(),
                reason: None,
                until: Some(1_797_303_600),
            }
        );
        assert!(parse_args(vec_s(&["pool", "hold", "claude:work", "--until", "Dec 14"])).is_err());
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
                relay_content: None,
            })
        );
        // The relay mode is asked for by name. No flag keeps the installed choice.
        let relay = |flags: &[&str]| {
            let mut args = vec!["daemon", "install"];
            args.extend_from_slice(flags);
            match parse_args(vec_s(&args)) {
                Ok(Command::DaemonInstall(opts)) => Ok(opts.relay_content),
                Ok(other) => panic!("unexpected {other:?}"),
                Err(error) => Err(error),
            }
        };
        assert_eq!(relay(&[]), Ok(None));
        assert_eq!(relay(&["--relay-content"]), Ok(Some(true)));
        assert_eq!(relay(&["--force", "--relay-content"]), Ok(Some(true)));
        assert_eq!(relay(&["--no-relay-content"]), Ok(Some(false)));
        for both in [
            &["--relay-content", "--no-relay-content"][..],
            &["--no-relay-content", "--relay-content"],
            &["--relay-content", "--relay-content"],
        ] {
            assert!(relay(both).is_err(), "{both:?}");
        }
        assert!(relay(&["--relay"]).is_err());
        // A forgotten path must not turn the next flag into the state file.
        assert!(relay(&["--state", "--relay-content"]).is_err());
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
            parse_args(vec_s(&["plugin", "ls"])).unwrap(),
            Command::PluginLs
        );
        assert_eq!(
            parse_args(vec_s(&["plugin", "test", "tokscale"])).unwrap(),
            Command::PluginTest {
                name: "tokscale".to_string(),
            }
        );
        assert_eq!(
            parse_args(vec_s(&["rex", "status"])).unwrap(),
            Command::RexStatus
        );
        assert_eq!(parse_args(vec_s(&["--help"])).unwrap(), Command::Help);
        assert_eq!(parse_args(vec_s(&["--version"])).unwrap(), Command::Version);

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
                label: "Work".to_string(),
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
                label: "Work AGY".to_string(),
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
                label: "two@example.com".to_string(),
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
        assert!(parse_args(vec_s(&["plugin"])).is_err());
        assert!(parse_args(vec_s(&["plugin", "test"])).is_err());
        assert!(parse_args(vec_s(&["plugin", "nope"])).is_err());
        assert!(parse_args(vec_s(&["rex", "nope"])).is_err());
        assert!(parse_args(vec_s(&["dispatch"])).is_err());
        assert!(parse_args(vec_s(&["dispatch", "--unknown", "hi"])).is_err());
        assert!(parse_args(vec_s(&["tasks", "extra"])).is_err());
        assert!(parse_args(vec_s(&["doctor", "--unknown"])).is_err());
    }

    #[test]
    fn forum_post_accepts_one_explicit_stdin_document() {
        assert_eq!(
            parse_args(vec_s(&["forum", "post", "--json-stdin"])).unwrap(),
            Command::ForumPost
        );
        for args in [
            vec!["forum", "post"],
            vec!["forum", "post", "message"],
            vec!["forum", "post", "--json-stdin", "--author", "Owner"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err());
        }
    }

    #[test]
    fn forum_show_accepts_one_post_reference_and_an_optional_projection() {
        for (args, location_only) in [
            (vec!["forum", "show", "post/p_123"], false),
            (vec!["forum", "show", "post/p_123", "--json"], false),
            (vec!["forum", "show", "post/p_123", "--location-json"], true),
        ] {
            assert_eq!(
                parse_args(vec_s(&args)).unwrap(),
                Command::ForumShow {
                    id: "p_123".into(),
                    location_only
                }
            );
        }
        for args in [
            vec!["forum", "show", "p_123"],
            vec!["forum", "show", "post/"],
            vec!["forum", "show", "post/nested/id"],
            vec!["forum", "show", "post/p_123", "--json", "extra"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err());
        }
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
    fn setup_facts_accept_only_catalog_and_local_read() {
        for args in [vec!["facts"], vec!["facts", "--json"]] {
            assert_eq!(parse_args(vec_s(&args)).unwrap(), Command::LocalFacts);
        }
        for args in [vec!["describe", "fact"], vec!["describe", "fact", "--json"]] {
            assert_eq!(parse_args(vec_s(&args)).unwrap(), Command::DescribeFact);
        }
        for args in [
            vec!["facts", "extra"],
            vec!["describe"],
            vec!["describe", "fact", "--json", "extra"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err());
        }
    }

    #[test]
    fn parses_only_the_local_host_health_read() {
        for args in [vec!["host", "health"], vec!["host", "health", "--json"]] {
            assert_eq!(parse_args(vec_s(&args)).unwrap(), Command::HostHealth);
        }
        for args in [
            vec!["host"],
            vec!["host", "other"],
            vec!["host", "health", "--other"],
            vec!["host", "health", "--json", "extra"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err());
        }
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

    // spec[verify health.sample.evidence]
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
    fn health_commands_are_local_and_never_accept_an_ambiguous_filter() {
        for args in [
            vec!["health"],
            vec!["health", "--json", "--session", "s"],
            vec![
                "health",
                "--mission",
                "m",
                "--harness",
                "h",
                "--model",
                "x",
                "--client",
                "cli",
            ],
            vec!["health", "development", "on"],
            vec!["health", "development", "off"],
        ] {
            assert!(parse_args(vec_s(&args)).is_ok(), "{args:?}");
        }
        for args in [
            vec!["health", "--session"],
            vec!["health", "--mission", "--json"],
            vec!["health", "--session", "s", "--session", "s2"],
            vec!["health", "--json", "--json"],
            vec!["health", "development"],
            vec!["health", "development", "on", "other"],
            vec!["health", "--json", "development", "on"],
        ] {
            assert!(parse_args(vec_s(&args)).is_err(), "{args:?}");
        }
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

    #[test]
    fn parses_cloud_and_login_commands() {
        assert_eq!(
            parse_args(vec_s(&["cloud", "link", "--json-stdin"])).unwrap(),
            Command::CloudLink
        );
        assert!(
            parse_args(vec_s(&[
                "cloud",
                "link",
                "--token",
                "should-not-be-on-argv"
            ]))
            .is_err()
        );
        assert_eq!(
            parse_args(vec_s(&["login"])).unwrap(),
            Command::Login { url: None }
        );
        assert_eq!(
            parse_args(vec_s(&["login", "--url", "https://vapor.town"])).unwrap(),
            Command::Login {
                url: Some("https://vapor.town".to_string()),
            }
        );
        assert_eq!(parse_args(vec_s(&["logout"])).unwrap(), Command::Logout);
        assert_eq!(
            parse_args(vec_s(&["cloud", "status"])).unwrap(),
            Command::CloudStatus
        );
        assert_eq!(
            parse_args(vec_s(&["daemon", "restart"])).unwrap(),
            Command::DaemonRestart { force: false }
        );
        assert_eq!(
            parse_args(vec_s(&["daemon", "restart", "--force"])).unwrap(),
            Command::DaemonRestart { force: true }
        );
        assert_eq!(
            parse_args(vec_s(&["self-update", "--check"])).unwrap(),
            Command::Update(vec_s(&["--check"]))
        );
        assert!(parse_args(vec_s(&["cloud"])).is_err());
        assert!(parse_args(vec_s(&["cloud", "nope"])).is_err());
        assert!(parse_args(vec_s(&["login", "--unknown"])).is_err());
        assert!(parse_args(vec_s(&["logout", "extra"])).is_err());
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
    fn parses_plugin_scaffolding_commands() {
        assert_eq!(
            parse_args(vec_s(&["plugin", "reload"])).unwrap(),
            Command::PluginReload
        );
        assert_eq!(
            parse_args(vec_s(&[
                "plugin",
                "eject",
                "builtin:session-namer",
                "--force"
            ]))
            .unwrap(),
            Command::PluginEject {
                builtin: "session-namer".into(),
                force: true,
                dir: None,
            }
        );
        assert!(parse_args(vec_s(&["plugin", "eject", "dispatcher"])).is_err());
        assert!(parse_args(vec_s(&["plugin", "eject"])).is_err());

        assert_eq!(
            parse_args(vec_s(&["plugin", "new", "notify"])).unwrap(),
            Command::PluginNew {
                name: "notify".into(),
                scaffold: Scaffold::Events(vec!["task_lifecycle".into()]),
                force: false,
                dir: None,
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "plugin",
                "new",
                "namer",
                "--capability",
                "name_task",
                "--dir",
                "/tmp/plugins"
            ]))
            .unwrap(),
            Command::PluginNew {
                name: "namer".into(),
                scaffold: Scaffold::Capability("name_task".into()),
                force: false,
                dir: Some(PathBuf::from("/tmp/plugins")),
            }
        );
        assert_eq!(
            parse_args(vec_s(&[
                "plugin",
                "new",
                "log",
                "--events",
                "limit_hit, task_removed"
            ]))
            .unwrap(),
            Command::PluginNew {
                name: "log".into(),
                scaffold: Scaffold::Events(vec!["limit_hit".into(), "task_removed".into()]),
                force: false,
                dir: None,
            }
        );
        for bad in [
            &["plugin", "new"][..],
            &["plugin", "new", "Bad Name"],
            &["plugin", "new", "x", "--events", "no_such_event"],
            &[
                "plugin",
                "new",
                "x",
                "--events",
                "limit_hit",
                "--capability",
                "name_task",
            ],
            &["plugin", "new", "x", "--nope"],
            &["plugin", "reload", "extra"],
        ] {
            assert!(parse_args(vec_s(bad)).is_err(), "{bad:?}");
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
        // spec[ref writing.send.once-per-request]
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
        // spec[ref writing.send.once-per-request]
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
        for (provider, wire) in [
            ("codex", "codex"),
            ("claude", "claude"),
            ("agy", "antigravity"),
        ] {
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
            &["pool", "hold", "claude:work", "--reason", "audit"],
            &["harness", "hold", "claude:work", "--reason", "audit"],
        ),
        (&["pool", "hold"], &["harness", "hold"]),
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

    // spec[verify naming.compat.alias]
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

    // spec[verify naming.compat.help]
    #[test]
    fn help_and_table_headers_show_only_glossary_names() {
        let help = crate::embedded_text::help().unwrap();
        let shown = [
            help.clone(),
            harness_table_header(),
            session_table_header(),
            plugin_table_header(),
        ];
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
            "vapor claude [--session <session-id>]",
            "<harness-id>",
        ] {
            assert!(help.contains(current), "help lacks `{current}`");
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

    #[test]
    fn harness_notes_keep_the_alias_and_distinguish_a_login_from_an_id() {
        let mut row: AccountRecord = serde_json::from_value(serde_json::json!({
            "id":"codex:office", "provider":"codex", "label":"Work", "readiness":"ready",
            "active_sessions":1, "active_frontier_sessions":0, "supports_images":true
        }))
        .unwrap();
        assert_eq!(row.display_name(), "Work");
        assert_eq!(harness_notes(&row, 10), "");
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
            "  (Pro Lite · label Work · same login as codex:home)"
        );
        row.label = "Work@example.test (local)".into();
        assert_eq!(
            harness_notes(&row, 10),
            "  (Pro Lite · same login as codex:home)"
        );
        row.readiness = AccountReadiness::SignedOut;
        let note = harness_notes(&row, 10);
        assert!(note.contains("Leave active sessions running"));
        assert!(!note.contains("Pro Lite") && !note.contains("codex:home"));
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
        assert!(guide.contains("vapor mission forum-claim-show <project> <work-item-id>"));
        assert!(guide.contains("--no-primer"));
        assert!(!guide.contains('\u{2014}'), "no em dashes");
    }

    #[test]
    fn ordinary_mission_passes_enable_native_auto_review_except_private_mailbox() {
        use crate::approvals::ApprovalMode;

        // Ordinary Mission passes inherit Auto approval mode for native provider auto-review.
        assert!(resolve_native_auto_review(
            LaunchAutoReviewScope::Mission {
                private_mailbox: false
            },
            false,
            ApprovalMode::Auto,
        ));
        assert!(!resolve_native_auto_review(
            LaunchAutoReviewScope::Mission {
                private_mailbox: false
            },
            false,
            ApprovalMode::Review,
        ));
        assert!(!resolve_native_auto_review(
            LaunchAutoReviewScope::Mission {
                private_mailbox: false
            },
            false,
            ApprovalMode::Off,
        ));

        // Private-mailbox Mission passes never enable native auto-review, even with an override.
        for override_flag in [false, true] {
            for mode in [ApprovalMode::Auto, ApprovalMode::Review, ApprovalMode::Off] {
                assert!(!resolve_native_auto_review(
                    LaunchAutoReviewScope::Mission {
                        private_mailbox: true
                    },
                    override_flag,
                    mode,
                ));
            }
        }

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
    fn scans_local_plugin_toml_and_json_manifests() {
        let dir = std::env::temp_dir().join(format!("vapor-plugin-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let p1 = dir.join(".config/vapor/plugins/tokscale");
        let p2 = dir.join(".config/vapor/plugins/custom-reset");
        fs::create_dir_all(&p1).unwrap();
        fs::create_dir_all(&p2).unwrap();

        fs::write(
            p1.join("plugin.toml"),
            "name = \"tokscale\"\n\
             mode = \"hook\"\n\
             events = [\n\
               \"session_ended\",\n\
               \"handoff_committed\",\n\
             ]\n\
             command = [\"tokscale\", \"sync\"]\n",
        )
        .unwrap();
        fs::write(
            p2.join("plugin.json"),
            r#"{"name":"custom-reset","mode":"hook","capabilities":["claim_reset"],"command":["/bin/true"],"enabled":false}"#,
        )
        .unwrap();

        let plugins = scan_local_plugins(&dir);
        assert_eq!(plugins.len(), 2);
        assert_eq!(plugins[0].name, "custom-reset");
        assert_eq!(plugins[0].capabilities, vec!["claim_reset"]);
        assert!(!plugins[0].enabled);
        assert_eq!(plugins[1].name, "tokscale");
        assert_eq!(
            plugins[1].events,
            vec!["session_ended", "handoff_committed"]
        );
        assert!(plugins[1].enabled);

        // Hidden dot-directories are ignored, and the offline CLI list includes the built-in namer.
        let hidden = dir.join(".config/vapor/plugins/.hidden");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(
            hidden.join("plugin.toml"),
            "name = \"hidden\"\ncommand = [\"/bin/true\"]\ncapabilities = [\"name_task\"]\n",
        )
        .unwrap();
        let listed = offline_plugin_list(&dir);
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].name, "builtin:session-namer");
        assert!(listed[0].builtin && listed[0].enabled);

        let _ = fs::remove_dir_all(&dir);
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
