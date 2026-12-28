// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Personal OpenCode sessions. The funding source never joins the subscription
//! pool. The pinned client receives a session-only loopback capability.

mod account;
mod api;
mod assist;
mod broker;
pub use broker::summary::SummaryRoute;
mod checkout;
mod install;
mod local;
mod login;
mod loopback;
mod models;
mod prompt;
mod task;
mod wallet;

use crate::approvals::{ApprovalMode, ApprovalSettings};
use crate::swap::settings::Permissions as SessionPermissions;
use account::{Account, print_ledger};
use api::Router;
use broker::{Cloud, Running, Target};
use prompt::ask;
use serde_json::{Value, json};
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use vapor_os::{paths::Platform, private_file, secrets};
use vapor_proto::settings::Saved as SavedSettings;
use vapor_providers::opencode::{
    allowance::Usd,
    request::{Automation, Review},
    routing::{CONTEXT, GLIMMER, OUTPUT, valid_model},
    search::SearchFilter,
};
use wallet::Wallet;

pub(super) const CHILD: &str = "VAPOR_OPENCODE_CHILD";
const USAGE: &str = "usage: vapor opencode [--here] [--no-zdr] [--auto | --approvals <auto|review|off>] [--no-auto-approve] [--no-auto-continue] [--model <organization/model> | --local [model] | status [--json] | setup [login|credits|local|--json] | install | login | logout | models [query] [--all] [--no-zdr] [--max-price <USD|off>] [--min-bench <0-100>] [--open-weight] | usage | credits | budget <USD|off> | resolve]";
const GONE: &str = "Automatic model choice is gone: run `vapor opencode --model ID` with an ID from `vapor opencode models`.";
const POLICY: &str = include_str!("opencode/policy.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchFlags {
    pub approvals: Option<ApprovalMode>,
    pub no_auto_approve: bool,
    pub no_auto_continue: bool,
    pub zdr: bool,
}

impl Default for LaunchFlags {
    fn default() -> Self {
        Self {
            approvals: None,
            no_auto_approve: false,
            no_auto_continue: false,
            zdr: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SessionPolicy {
    pub automation: Automation,
    pub approval_mode: ApprovalMode,
}

impl Default for SessionPolicy {
    fn default() -> Self {
        Self {
            automation: Automation::default(),
            approval_mode: ApprovalMode::Auto,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Status {
        json: bool,
    },
    Setup(assist::Page),
    Handoff(assist::Source),
    Install,
    Login,
    Logout,
    Models {
        filter: SearchFilter,
    },
    Usage,
    Credits,
    Budget(Option<Usd>),
    Resolve,
    Start {
        model: Option<String>,
        openrouter: bool,
        flags: LaunchFlags,
    },
    Local {
        model: Option<String>,
        flags: LaunchFlags,
    },
    /// The session with this ID, in the pane that the daemon opened for it.
    Task(String),
    Version,
    Help,
}

fn env_on(value: Option<&str>) -> bool {
    value.is_none_or(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "1" | "true" | "on" | "yes" | "y" | "enable" | "enabled"
        )
    })
}

fn read_optional(path: &Path) -> Option<Result<String, String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(Ok(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => Some(Err(error.to_string())),
    }
}

pub(super) fn resolve_policy(
    home: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
    flags: LaunchFlags,
    saved_options: Option<&Value>,
) -> SessionPolicy {
    let approvals_file = home.and_then(|dir| read_optional(&ApprovalSettings::path(dir)));
    let env_mode = env("VAPOR_APPROVALS");
    let (resolved, _) = ApprovalSettings::resolve(
        approvals_file
            .as_ref()
            .map(|entry| entry.as_deref().map_err(Clone::clone)),
        env_mode.as_deref(),
    );
    let mut mode = if flags.no_auto_approve || !env_on(env("VAPOR_AUTO_APPROVE").as_deref()) {
        ApprovalMode::Off
    } else if let Some(explicit) = flags.approvals {
        explicit
    } else {
        resolved.mode
    };
    let saved_settings = match home.and_then(|dir| read_optional(&dir.join(SavedSettings::FILE))) {
        None => SavedSettings::default(),
        Some(Ok(text)) => {
            SavedSettings::read(Some(&text)).unwrap_or_else(|_| SavedSettings::careful())
        }
        Some(Err(_)) => SavedSettings::careful(),
    };
    let mut continue_turns = saved_settings.continue_turns.unwrap_or(true)
        && env_on(env("VAPOR_AUTO_CONTINUE").as_deref())
        && !flags.no_auto_continue;

    if let Some(options) = saved_options {
        let saved_mode = match options["permissions"].as_str() {
            Some(raw) => match raw.strip_prefix("no-copy:").unwrap_or(raw) {
                "fixed-auto" => ApprovalMode::Auto,
                "fixed-review" => ApprovalMode::Review,
                value => ApprovalMode::parse(value).unwrap_or(ApprovalMode::Off),
            },
            None => ApprovalMode::Off,
        };
        mode = SessionPermissions::restrict(saved_mode, mode);
        if options["retries"] != Value::Bool(true) {
            continue_turns = false;
        }
    }

    SessionPolicy {
        automation: Automation {
            auto_approve: mode == ApprovalMode::Auto,
            continue_turns,
        },
        approval_mode: mode,
    }
}

pub(super) fn parse(args: Vec<String>) -> Result<Action, String> {
    if args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--choice" | "--min-terminal-score" | "benchmarks"
        )
    }) {
        return Err(GONE.into());
    }
    let mut here = false;
    let mut flags = LaunchFlags::default();
    let mut has_session_flag = false;
    let mut no_zdr = false;
    let mut rest = Vec::with_capacity(args.len());
    let mut want_approvals = false;
    for arg in args {
        if want_approvals {
            want_approvals = false;
            if arg.is_empty() || arg.starts_with('-') {
                return Err("flag `--approvals` requires auto, review or off".into());
            }
            flags.approvals = Some(ApprovalMode::parse(&arg).unwrap_or(ApprovalMode::Off));
            continue;
        }
        if let Some(mode) = arg.strip_prefix("--approvals=") {
            has_session_flag = true;
            flags.approvals = Some(ApprovalMode::parse(mode).unwrap_or(ApprovalMode::Off));
            continue;
        }
        match arg.as_str() {
            "--here" => here = true,
            "--no-zdr" => {
                no_zdr = true;
                flags.zdr = false;
            }
            "--auto" => {
                has_session_flag = true;
                flags.approvals = Some(ApprovalMode::Auto);
            }
            "--approvals" => {
                has_session_flag = true;
                want_approvals = true;
            }
            "--no-auto-approve" => {
                has_session_flag = true;
                flags.no_auto_approve = true;
            }
            "--no-auto-continue" => {
                has_session_flag = true;
                flags.no_auto_continue = true;
            }
            _ => rest.push(arg),
        }
    }
    if want_approvals {
        return Err("flag `--approvals` requires auto, review or off".into());
    }
    if flags.no_auto_approve {
        flags.approvals = Some(ApprovalMode::Off);
    }
    if rest.first().map(String::as_str) == Some("models") {
        if here || has_session_flag {
            return Err(USAGE.into());
        }
        let filter = parse_models_filter(&rest[1..], !no_zdr)?;
        return Ok(Action::Models { filter });
    }
    let action = match rest.as_slice() {
        [] => Action::Start {
            model: None,
            openrouter: false,
            flags,
        },
        [op] => match op.as_str() {
            "status" => Action::Status { json: false },
            "setup" => Action::Setup(assist::Page::Connect),
            "install" => Action::Install,
            "login" => Action::Login,
            "logout" => Action::Logout,
            "usage" => Action::Usage,
            "credits" => Action::Credits,
            "resolve" => Action::Resolve,
            "--local" => Action::Local { model: None, flags },
            "--help" | "-h" => Action::Help,
            "--version" | "-v" => Action::Version,
            _ => return Err(USAGE.into()),
        },
        [cmd, flag] if cmd == "status" && flag == "--json" => Action::Status { json: true },
        [cmd, flag] if cmd == "setup" && flag == "--json" => {
            Action::Handoff(assist::Source::Choose)
        }
        [cmd, page, flag] if cmd == "setup" && flag == "--json" => {
            Action::Handoff(match page.as_str() {
                "local" => assist::Source::Ollama,
                "auto" => assist::Source::OpenRouter,
                _ => return Err(USAGE.into()),
            })
        }
        [cmd, page] if cmd == "setup" => Action::Setup(match page.as_str() {
            "login" => assist::Page::Login,
            "auto" => assist::Page::Choose,
            "credits" => assist::Page::Credits,
            "local" => assist::Page::Local,
            _ => return Err(USAGE.into()),
        }),
        [flag, id]
            if matches!(flag.as_str(), "--model" | "--local")
                && vapor_core::choice::deepseek_flash(id) =>
        {
            return Err(
                "DeepSeek Flash is unavailable. Run vapor opencode to choose another model.".into(),
            );
        }
        [flag, id] if flag == "--model" && valid_model(id) => Action::Start {
            model: Some(id.clone()),
            openrouter: true,
            flags,
        },
        [flag, id] if flag == "--local" && local::valid(id) => Action::Local {
            model: Some(id.clone()),
            flags,
        },
        [flag, id] if flag == "--task" && !id.is_empty() => Action::Task(id.clone()),
        [cmd, amount] if cmd == "budget" => Action::Budget(account::amount(amount)?),
        _ => return Err(USAGE.into()),
    };
    // Session flags apply only when starting OpenCode; --no-zdr applies only to OpenRouter.
    if (here || has_session_flag) && !matches!(action, Action::Start { .. } | Action::Local { .. })
    {
        return Err(USAGE.into());
    }
    if no_zdr && !matches!(action, Action::Start { .. }) {
        return Err(USAGE.into());
    }
    Ok(action)
}

fn parse_models_filter(args: &[String], zdr_only: bool) -> Result<SearchFilter, String> {
    let mut filter = SearchFilter {
        zdr_only,
        ..SearchFilter::default()
    };
    let mut query_parts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--all" {
            filter.unrestricted = true;
        } else if arg == "--open-weight" {
            filter.open_weight_only = true;
        } else if let Some(val) = arg.strip_prefix("--max-price=") {
            apply_max_price(&mut filter, val)?;
        } else if arg == "--max-price" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err("flag `--max-price` requires a USD/M amount or off".into());
            };
            apply_max_price(&mut filter, val)?;
        } else if let Some(val) = arg.strip_prefix("--min-bench=") {
            filter.min_bench = Some(parse_bench(val)?);
        } else if arg == "--min-bench" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err("flag `--min-bench` requires an integer score from 0 to 100".into());
            };
            filter.min_bench = Some(parse_bench(val)?);
        } else if arg.starts_with('-') {
            return Err(USAGE.into());
        } else {
            query_parts.push(arg);
        }
        i += 1;
    }
    if !query_parts.is_empty() {
        filter.query = Some(query_parts.join(" "));
    }
    Ok(filter)
}

fn apply_max_price(filter: &mut SearchFilter, raw: &str) -> Result<(), String> {
    filter.default_price_cap = false;
    if raw.eq_ignore_ascii_case("off") {
        filter.max_output = None;
        return Ok(());
    }
    let output = Usd::per_million_limit(raw).ok_or_else(|| {
        "Enter a positive USD-per-million output cap such as 15, or off.".to_owned()
    })?;
    filter.max_output = Some(output);
    Ok(())
}

fn parse_bench(raw: &str) -> Result<u16, String> {
    raw.parse::<u16>()
        .ok()
        .filter(|n| *n <= 100)
        .ok_or_else(|| "Enter an integer benchmark score from 0 to 100.".to_owned())
}

fn confirm(message: &str) -> Result<bool, String> {
    Ok(ask(message)?
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "y" | "yes")))
}

// Both model pickers use an empty answer to cancel. A typed q can be
// a model filter, so only the surrounding menus reserve it for cancel.
fn model_query(message: &str) -> Result<String, String> {
    Ok(ask(message)?.unwrap_or_default())
}

fn choose(
    ids: &[String],
    mut prompt: impl FnMut(&str) -> Result<String, String>,
) -> Result<Option<&str>, String> {
    const PAGE: usize = 8;
    let mut query = String::new();
    let mut offset = 0;
    loop {
        let matches = ids
            .iter()
            .filter(|id| id.to_ascii_lowercase().contains(&query))
            .collect::<Vec<_>>();
        let end = (offset + PAGE).min(matches.len());
        let visible = &matches[offset..end];
        if visible.is_empty() {
            eprintln!("No matches. Try a different filter.");
        } else {
            eprintln!("\nModels · {}–{} of {}", offset + 1, end, matches.len());
            for (i, id) in visible.iter().enumerate() {
                eprintln!("  {}  {id}", i + 1);
            }
        }
        let input = prompt("Number or filter · > next · < back · / reset · Enter cancels")?;
        match input.as_str() {
            "" => return Ok(None),
            "/" => {
                query.clear();
                offset = 0;
            }
            ">" => {
                if end < matches.len() {
                    offset = end;
                }
            }
            "<" => offset = offset.saturating_sub(PAGE),
            id => {
                if let Ok(n) = id.parse::<usize>()
                    && let Some(index) = n.checked_sub(1)
                    && let Some(choice) = visible.get(index)
                {
                    return Ok(Some(choice));
                }
                if let Some(choice) = ids.iter().find(|x| *x == id) {
                    return Ok(Some(choice));
                }
                query = id.to_ascii_lowercase();
                offset = 0;
            }
        }
    }
}

struct Conversation {
    id: String,
    resumed: bool,
    mission: bool,
    prompt: Option<String>,
}

struct Profile {
    root: PathBuf,
    binary: PathBuf,
    conversation: Option<Conversation>,
}

impl Profile {
    fn configured(
        &self,
        target: &Target,
        address: SocketAddr,
        token: &str,
        automation: Automation,
    ) -> Command {
        let provider = target.provider();
        let (base, context, output) = match target {
            Target::Cloud(cloud) => {
                let (context, output) = cloud
                    .catalog
                    .get(&cloud.model)
                    .map_or((CONTEXT, OUTPUT), |o| (o.context, o.max_output));
                ("api/v1", context, output)
            }
            Target::Local(device) => ("v1", device.context, OUTPUT),
        };
        // A replacement authorization gets fresh conversations and caches.
        // Switching models on the same connection preserves the profile.
        let mut store = self.root.join(provider);
        if let Target::Cloud(cloud) = target {
            store.push(cloud.login.id());
        }
        let id = target.model();
        let mut config: Value = serde_json::from_str(POLICY).expect("bundled OpenCode policy");
        config["model"] = format!("{provider}/{id}").into();
        config["agents"]["build"]["model"] = config["model"].clone();
        config["agents"]["build"]["steps"] = target.review().steps_with(automation).into();
        config["compaction"]["auto"] = json!(automation.continue_turns);
        config["compaction"]["background"] = json!(false);
        config["enabled_providers"] = json!([provider]);
        let mut models = json!({(id):{"name":id,"limit":{"context":context,"output":output}}});
        if let Target::Cloud(cloud) = target {
            for offer in cloud.offers() {
                models[&offer.id] = json!({"name":offer.id,
                    "limit":{"context":offer.context,"output":offer.max_output}});
            }
        }
        config["provider"][provider] = json!({
            "options":{"baseURL":format!("http://{address}/{base}"),"apiKey":token},
            "models":models
        });
        config["permissions"] = target.review().permissions_with(automation.auto_approve);
        config["policies"][1]["resource"] = json!(provider);
        if let Some(policies) = config["policies"].as_array_mut() {
            for policy in policies {
                if policy["action"] == "experimental.tool.auto" {
                    policy["effect"] = json!(if automation.auto_approve {
                        "allow"
                    } else {
                        "deny"
                    });
                }
            }
        }
        let mut cmd = Command::new(&self.binary);
        cmd.env_clear();
        for key in [
            "HOME",
            "PATH",
            "TERM",
            "COLORTERM",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "SHELL",
            "USER",
            "LOGNAME",
            "TMPDIR",
            "TZ",
        ] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for (key, dir) in [
            ("XDG_DATA_HOME", "data"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_STATE_HOME", "state"),
        ] {
            cmd.env(key, store.join(dir));
        }
        cmd.env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_CLAUDE_CODE", "1")
            .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
            .env(CHILD, "1")
            .env("OPENCODE_CONFIG_CONTENT", config.to_string());
        cmd
    }

    fn launch(
        &self,
        target: &Target,
        address: SocketAddr,
        token: &str,
        automation: Automation,
    ) -> Command {
        let mut cmd = self.configured(target, address, token, automation);
        cmd.arg("--standalone");
        self.add_tui_args(&mut cmd, automation);
        cmd
    }

    fn add_tui_args(&self, cmd: &mut Command, automation: Automation) {
        if automation.auto_approve {
            cmd.arg("--auto");
        }
        if let Some(conversation) = &self.conversation {
            cmd.arg(format!("--session={}", conversation.id));
            if let Some(prompt) = &conversation.prompt {
                cmd.arg(format!("--prompt={prompt}"));
            }
        }
    }
}

/// Only the active managed profile can supply a conversation. Reading
/// the allowance snapshot neither opens the password store nor locks a turn.
pub fn opencode_data(home: &Path, local: bool) -> Option<PathBuf> {
    let root = home.join(".local/share/vapor-opencode");
    let wallet = assist::inspect_wallet(&root).ok()?;
    let profiles = root.join("managed");
    let profile = if local {
        profiles.join("ollama")
    } else {
        profiles
            .join("openrouter")
            .join(wallet.snapshot().ok()?.connection?)
    };
    Some(profile.join("data"))
}

fn profile_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Set HOME to an absolute path before running vapor opencode.")?;
    Ok(home.join(".local/share/vapor-opencode"))
}

fn root() -> Result<PathBuf, String> {
    let root = profile_path()?;
    private_file::create_dir(&root, true).map_err(|e| e.to_string())?;
    if private_file::is_private(&root.metadata().map_err(|e| e.to_string())?) != Some(true) {
        return Err(
            "The OpenCode profile is shared. Restrict ~/.local/share/vapor-opencode to its owner."
                .into(),
        );
    }
    Ok(root)
}

fn profile(root: &Path, installing: bool) -> Result<Option<Profile>, String> {
    let release = install::release()?;
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let binary = match release.find(root, &paths)? {
        Some(path) => path,
        None => {
            if !installing
                && !confirm(&format!(
                    "Install OpenCode {} from GitHub? [y/N]",
                    install::VERSION
                ))?
            {
                return Ok(None);
            }
            release.install(root)?
        }
    };
    Ok(Some(Profile {
        root: root.join("managed"),
        binary,
        conversation: None,
    }))
}

fn describe(review: Review, automation: Automation) {
    match (review, automation.auto_approve) {
        (Review::Supervised, true) => {
            eprintln!("Auto-approving edits, commands, and web access in OpenCode (--auto).");
        }
        (Review::ReadOnly, true) => {
            eprintln!("Read-only tools auto-approved in OpenCode (--auto).");
        }
        (Review::Supervised, false) => {
            eprintln!("Review edits, commands, and web access in OpenCode.");
        }
        (Review::ReadOnly, false) => {
            eprintln!("Read-only tools. Review each file request in OpenCode.");
        }
    }
    eprintln!(
        "Up to {} model steps per prompt, including tool replies.",
        review.steps_with(automation)
    );
    if automation.continue_turns {
        eprintln!("Continuation is on within your weekly allowance.");
    } else {
        eprintln!("Continuation is off. Review output limits before continuing.");
    }
}

fn manual_tools(policy: SessionPolicy) -> SessionPolicy {
    SessionPolicy {
        automation: Automation {
            auto_approve: false,
            ..policy.automation
        },
        approval_mode: ApprovalMode::Off,
    }
}

fn effective_local_policy(
    policy: SessionPolicy,
    device: &local::Device,
    explicit_auto: bool,
) -> SessionPolicy {
    if device.weights.is_glimmer_tag() && !explicit_auto {
        manual_tools(policy)
    } else {
        policy
    }
}

async fn start_local(
    root: &Path,
    pin: Option<String>,
    conversation: Option<Conversation>,
    policy: SessionPolicy,
    explicit_auto: bool,
) -> Result<Option<Running>, String> {
    let Some(device) = local::select(pin.as_deref()).await? else {
        return Ok(None);
    };
    eprintln!(
        "Ollama · {}\nOpenCode sends prompts to Ollama on this computer.\nOpenRouter does not bill local requests.",
        device.weights.id
    );
    let policy = effective_local_policy(policy, &device, explicit_auto);
    let target = Target::Local(device);
    eprintln!(
        "Folder · {:?}",
        std::env::current_dir().map_err(|e| e.to_string())?
    );
    describe(target.review(), policy.automation);
    if !confirm("Start in this folder? [y/N]")? {
        return Ok(None);
    }
    let Some(mut profile) = profile(root, false)? else {
        return Ok(None);
    };
    profile.conversation = conversation;
    broker::start(profile, target, policy).await.map(Some)
}

/// Suggesting Glimmer in search keeps its prior requirement for interactive
/// review unless the person explicitly passes `--auto`.
fn effective_cloud_policy(
    policy: SessionPolicy,
    offer: &vapor_providers::opencode::routing::Offer,
    explicit_auto: bool,
) -> SessionPolicy {
    if !explicit_auto && (offer.reviewed().is_none() || offer.id == GLIMMER.id) {
        manual_tools(policy)
    } else {
        policy
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_cloud(
    root: &Path,
    account: &Account,
    login: secrets::openrouter::Login,
    pin: Option<String>,
    conversation: Option<Conversation>,
    policy: SessionPolicy,
    zdr: bool,
    explicit_auto: bool,
) -> Result<Option<Running>, String> {
    let router = account.router;
    let wallet = account.wallet.clone();
    account.reconcile(&login).await?;
    let mut ledger = wallet.read()?;
    if ledger.connection.as_deref() == Some(login.id())
        && (ledger.pending.is_some() || ledger.paused)
    {
        account.resolve()?;
        ledger = wallet.read()?;
    }
    broker::ready(&ledger, login.id())?;
    let ((catalog, raw), usage, balance) = tokio::try_join!(
        router.catalog_with_raw(&login, zdr),
        router.usage(&login),
        router.balance(&login)
    )?;
    let funds = broker::available(&ledger, usage, balance);
    let id = match pin {
        Some(id) => id,
        None => {
            let signals = router.search_signals(&login).await;
            let Some(id) = account::choose_model(&catalog, &signals, zdr, model_query)? else {
                return Ok(None);
            };
            id
        }
    };
    account::print_usage(usage, balance, &ledger);
    let offer = match catalog.get(&id) {
        Some(offer) => offer,
        None if zdr && raw.get(&id).is_some() => {
            return Err(
                "That model has no OpenRouter Zero Data Retention endpoint. Pass --no-zdr to allow providers that may retain prompts."
                    .into(),
            );
        }
        None => {
            return Err(
                "That model is unavailable. Run vapor opencode models --all to search eligible IDs."
                    .into(),
            );
        }
    };
    account::print_offer(offer);
    let minimum = offer.maximum;
    if minimum > funds {
        let reason = if ledger.remaining(usage.weekly).is_some_and(|v| v < minimum) {
            "The hold exceeds this week’s allowance. Choose a lower-cost model or wait for the reset."
        } else if usage.remaining.is_some_and(|v| v < minimum) {
            "The hold exceeds an OpenRouter spending limit. Review the limit on OpenRouter."
        } else {
            "The hold exceeds the OpenRouter balance. Run vapor opencode credits or choose a lower-cost model."
        };
        return Err(reason.into());
    }
    let policy = effective_cloud_policy(policy, offer, explicit_auto);
    let uncurated_manual = offer.reviewed().is_none() && !policy.automation.auto_approve;
    // [missions.any-client] A worker keeps the model assigned by its mission.
    let others = if conversation.as_ref().is_some_and(|c| c.mission) {
        Vec::new()
    } else {
        models::alternatives(&catalog, offer, funds, policy, explicit_auto)
    };
    if zdr {
        eprintln!(
            "Final charges can exceed the hold.\n\nOpenRouter bills per request.\nLinked providers can also bill you directly.\nZero Data Retention is on: upstream providers are asked not to retain prompts, while OpenRouter safety checks apply."
        );
    } else {
        eprintln!(
            "Final charges can exceed the hold.\n\nOpenRouter bills per request.\nLinked providers can also bill you directly.\nZero Data Retention is off (--no-zdr): prompts and code can reach OpenRouter and model hosts that may retain data."
        );
    }
    eprintln!(
        "Folder · {:?}",
        std::env::current_dir().map_err(|e| e.to_string())?
    );
    if uncurated_manual {
        eprintln!(
            "Non-curated OpenRouter model: review edits, commands, and web access in OpenCode (pass --auto to auto-approve)."
        );
    }
    describe(catalog.review(&id), policy.automation);
    let Some(switches) = models::review(&others)? else {
        return Ok(None);
    };
    let target = Target::Cloud(Cloud {
        router,
        wallet,
        login,
        catalog,
        model: id,
        switches,
        zdr,
    });
    let Some(mut profile) = profile(root, false)? else {
        return Ok(None);
    };
    profile.conversation = conversation;
    broker::start(profile, target, policy).await.map(Some)
}

async fn setup(
    root: &Path,
    account: &Account,
    conversation: Option<Conversation>,
    policy: SessionPolicy,
    zdr: bool,
    explicit_auto: bool,
) -> Result<Option<Running>, String> {
    let zdr_note = if zdr {
        "ZDR on by default"
    } else {
        "ZDR off via --no-zdr"
    };
    eprintln!(
        "OpenCode honors Vapor's approval and continuation settings.\nNo subscription rotation. Weekly allowance applies to every OpenRouter step.\n  l  Ollama · local models on this computer\n  o  OpenRouter · paid per request ({zdr_note})\n  q  Cancel"
    );
    loop {
        let Some(reply) = ask("Choose a source · Enter cancels")? else {
            return Ok(None);
        };
        match reply.to_ascii_lowercase().as_str() {
            "l" => return start_local(root, None, conversation, policy, explicit_auto).await,
            "o" => break,
            "" | "q" => return Ok(None),
            _ => eprintln!("Choose l for Ollama, o for OpenRouter, or q to cancel."),
        }
    }
    let Some(login) = account.login_or_connect().await? else {
        return Ok(None);
    };
    connected(
        root,
        account,
        login,
        conversation,
        policy,
        zdr,
        explicit_auto,
        checkout::open,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn connected(
    root: &Path,
    account: &Account,
    login: secrets::openrouter::Login,
    conversation: Option<Conversation>,
    policy: SessionPolicy,
    zdr: bool,
    explicit_auto: bool,
    mut open: impl FnMut() -> Result<(), String>,
) -> Result<Option<Running>, String> {
    use account::Next;
    let mut next = account.status(&login).await?;
    let mut opened_checkout = false;
    loop {
        let (primary, key) = match next {
            // A payment may still be processing. Lead with a refresh.
            Next::Fund if opened_checkout => ("Refresh balance · check before paying again", "u"),
            Next::Fund => ("Add credits · private checkout", "c"),
            Next::Review => ("Review pending charges", "r"),
            Next::Refresh => ("Refresh usage · spending limit reached", "u"),
            Next::Start => ("Choose a model", "m"),
        };
        eprintln!("\n  {key}      {primary}");
        if next == Next::Review {
            eprintln!("  u      Refresh usage");
        } else {
            if key != "m" {
                eprintln!("  m      Choose a model");
            }
            if key != "c" {
                eprintln!("  c      Add credits");
            }
            eprintln!("  b      Set weekly allowance");
            if key != "u" {
                eprintln!("  u      Refresh usage");
            }
        }
        eprintln!("  q      Cancel");
        let Some(reply) = ask("OpenRouter choice · Enter cancels")? else {
            return Ok(None);
        };
        next = match reply.to_ascii_lowercase().as_str() {
            "m" if next != Next::Review => {
                return start_cloud(
                    root,
                    account,
                    login,
                    None,
                    conversation,
                    policy,
                    zdr,
                    explicit_auto,
                )
                .await;
            }
            "c" if next != Next::Review => {
                opened_checkout = true;
                account.credits(&login, &mut open).await?
            }
            "b" if next != Next::Review => {
                let current = account.wallet.snapshot()?.limit;
                let account::LimitChoice::Apply(limit) = account::choose_limit(current)? else {
                    return Ok(None);
                };
                account.set_budget(limit)?;
                account.status(&login).await?
            }
            "r" if next == Next::Review => {
                account.resolve()?;
                account.status(&login).await?
            }
            "u" => account.status(&login).await?,
            "" | "q" => return Ok(None),
            _ => {
                eprintln!("Choose an action above.");
                continue;
            }
        };
    }
}

pub(super) async fn finish(running: Option<Running>) -> Result<i32, String> {
    match running {
        Some(client) => {
            let finish = vapor_telemetry::global()
                .map(|r| r.start_feature(vapor_telemetry::Feature::OpencodeLaunch));
            let result = broker::run(client).await;
            if let Some(report) = finish {
                report(crate::telemetry::client_result(&result));
            }
            result
        }
        None => Ok(0),
    }
}

pub(super) async fn run(action: Action) -> Result<i32, String> {
    if !matches!(
        action,
        Action::Help | Action::Status { .. } | Action::Version | Action::Logout | Action::Task(_)
    ) {
        vapor_providers::connections::allow_subscriptions()?;
    }
    if action != Action::Help {
        install::require_host(Platform::current())?;
    }
    if action == Action::Help {
        println!(
            "{USAGE}
On macOS or Linux, run vapor opencode for guided setup.
Choose l for local Ollama or o for OpenRouter.
OpenRouter bills per request.
OpenCode starts in auto mode by default, honoring Vapor's approval, continuation, and weekly allowance settings. These sessions run outside the subscription pool.
  status       Check installation and OpenRouter setup offline, with --json
  setup local  Let the person choose an Ollama model in a separate terminal
  setup        Install OpenCode and offer OpenRouter sign-in
  setup PAGE   Open login or credits for the person to review
  setup --json         Request the source chooser from a local app
  setup local --json   Request the Ollama terminal from a local app
  setup auto --json    Request the paid OpenRouter terminal from a local app
  models [QUERY] Search OpenRouter models (defaults: ZDR, <=$15/M out, active traffic/benchmarks)
  models effort:high  Find models that list high effort on OpenRouter
  models persistent   Find models that list persistent mode
  These filters show OpenRouter capabilities. They leave OpenCode settings alone.
  Vapor skips models when it can't bound the cost of a request.
  models --all Show all eligible OpenRouter IDs without default traffic/price filters
  models --max-price USD|off  Override the output price ceiling in USD per million tokens
  models --min-bench N  Require a coding benchmark score of at least N (0-100)
  models --open-weight  Show open-weight models only
  --model ID   Start with an eligible OpenRouter model by ID (ZDR enabled by default)
  --no-zdr     Allow OpenRouter providers without Zero Data Retention
  --local [ID] Choose installed Ollama weights or pin one by ID
  --auto       Launch OpenCode in auto-approval mode
  --approvals MODE  Override approvals for this session (auto, review, or off)
  --no-auto-approve Ask for each tool request in OpenCode
  --no-auto-continue Stop automatic continuation on output limits
  login        Connect OpenRouter in your browser
  credits      Add OpenRouter credits in a private payment window
  budget USD   Set a weekly allowance on this computer, or use off
  usage        Refresh spending, credits, and pending receipts
  resolve      Review an interrupted request or an unexpected charge
  logout       Disconnect this computer
  install      Install the pinned OpenCode release"
        );
        return Ok(0);
    }
    match action {
        Action::Version => {
            // Vapor runs only this one.
            println!("{}", install::VERSION);
            return Ok(0);
        }
        Action::Status { json } => return assist::status(json),
        Action::Setup(page) => return assist::setup(page),
        Action::Handoff(source) => return assist::handoff(source),
        Action::Task(id) => return task::run(&id).await,
        Action::Start { .. } | Action::Local { .. } => return task::by_hand(action).await,
        Action::Install => {
            profile(&root()?, true)?;
            println!(
                "OpenCode {} is ready. Run vapor opencode.",
                install::VERSION
            );
            return Ok(0);
        }
        _ => (),
    }
    finish(personal(action, None, None).await?).await
}

/// Only a person opening search can request the catalog. The screen gets neither
/// the login nor a way to start a session from a search query.
pub(crate) async fn openrouter_models() -> Result<Box<dyn vapor_home::openrouter::Catalog>, String>
{
    crate::client::require_person_context("OpenCode")?;
    let _ = secrets::protect_process();
    let account = Account {
        wallet: assist::inspect_wallet(&profile_path()?)?,
        router: Router::OpenRouter,
    };
    let login = account
        .load()?
        .ok_or("OpenRouter is disconnected. Run vapor opencode login.")?;
    let models = account.models(&login, true).await?;
    if models.catalog.offers().next().is_none() {
        return Err(
            "No eligible OpenRouter models with Zero Data Retention. Check your OpenRouter access."
                .into(),
        );
    }
    Ok(Box::new(models))
}

async fn personal(
    action: Action,
    conversation: Option<Conversation>,
    saved_options: Option<&Value>,
) -> Result<Option<Running>, String> {
    crate::client::require_person_context("OpenCode")?;
    if !matches!(action, Action::Models { .. } | Action::Usage)
        && !(io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal())
    {
        return Err("Run vapor opencode in an interactive terminal.".into());
    }
    let account = Account {
        wallet: match action {
            Action::Models { .. } => assist::inspect_wallet(&profile_path()?)?,
            _ => Wallet(root()?),
        },
        router: Router::OpenRouter,
    };
    let root = account.wallet.0.as_path();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let _ = secrets::protect_process();
    vapor_os::process::adopt_orphans();
    match action {
        Action::Help
        | Action::Version
        | Action::Status { .. }
        | Action::Setup(_)
        | Action::Handoff(_)
        | Action::Task(_)
        | Action::Install => unreachable!(),
        Action::Local { model, flags } => {
            let policy = resolve_policy(
                home.as_deref(),
                |key| std::env::var(key).ok(),
                flags,
                saved_options,
            );
            return start_local(
                root,
                model,
                conversation,
                policy,
                flags.approvals == Some(ApprovalMode::Auto),
            )
            .await;
        }
        Action::Start {
            model: None,
            openrouter: false,
            flags,
        } => {
            let policy = resolve_policy(
                home.as_deref(),
                |key| std::env::var(key).ok(),
                flags,
                saved_options,
            );
            return setup(
                root,
                &account,
                conversation,
                policy,
                flags.zdr,
                flags.approvals == Some(ApprovalMode::Auto),
            )
            .await;
        }
        Action::Login => {
            if let Some(login) = account.connect().await? {
                account.status(&login).await?;
            }
        }
        Action::Logout => account.logout()?,
        Action::Budget(limit) => {
            if limit.is_some() || confirm("Remove this computer’s weekly allowance? [y/N]")? {
                account.set_budget(limit)?;
            }
        }
        Action::Resolve => account.resolve()?,
        Action::Models { .. }
        | Action::Usage
        | Action::Credits
        | Action::Start {
            openrouter: true, ..
        }
        | Action::Start { model: Some(_), .. } => {
            let login = if matches!(action, Action::Usage | Action::Models { .. }) {
                let Some(login) = account.load()? else {
                    let state = if action == Action::Usage {
                        account.wallet.read()?
                    } else {
                        account.wallet.snapshot()?
                    };
                    if action == Action::Usage {
                        print_ledger(&state);
                    }
                    if let Some(message) = account::review(&state) {
                        return Err(if action == Action::Usage {
                            "OpenRouter is disconnected."
                        } else {
                            message
                        }
                        .into());
                    }
                    return Err("OpenRouter is disconnected. Run vapor opencode login.".into());
                };
                login
            } else {
                let Some(login) = account.login_or_connect().await? else {
                    return Ok(None);
                };
                login
            };
            match action {
                Action::Models { filter } => {
                    let models = account.models(&login, filter.zdr_only).await?;
                    account::print_models(
                        &models.catalog,
                        &models.signals,
                        &filter,
                        &mut io::stdout().lock(),
                    )?;
                }
                Action::Usage => {
                    if account.status(&login).await? == account::Next::Fund {
                        eprintln!("Add credits with vapor opencode credits.");
                    }
                }
                Action::Credits => {
                    account.credits(&login, checkout::open).await?;
                }
                Action::Start { model, flags, .. } => {
                    let policy = resolve_policy(
                        home.as_deref(),
                        |key| std::env::var(key).ok(),
                        flags,
                        saved_options,
                    );
                    return start_cloud(
                        root,
                        &account,
                        login,
                        model,
                        conversation,
                        policy,
                        flags.zdr,
                        flags.approvals == Some(ApprovalMode::Auto),
                    )
                    .await;
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_chooser_cannot_supply_a_model_or_a_prompt() {
        for (args, source) in [
            (vec!["--json"], assist::Source::Choose),
            (vec!["local", "--json"], assist::Source::Ollama),
            (vec!["auto", "--json"], assist::Source::OpenRouter),
        ] {
            let mut argv = vec!["setup".to_string()];
            argv.extend(args.into_iter().map(String::from));
            assert_eq!(parse(argv.clone()).unwrap(), Action::Handoff(source));
            for extra in ["--model", "--json", "draft"] {
                let mut more = argv.clone();
                more.push(extra.into());
                assert!(parse(more).is_err());
            }
        }
    }

    // [prompt.models]
    #[test]
    fn deepseek_flash_is_unavailable_for_direct_starts() {
        for (flag, id) in [
            ("--model", "deepseek/deepseek-v4.1-flash-1214"),
            ("--model", "deepseek/deepseek-v4-flash:free"),
            ("--local", "DeepSeek-V4.1-Flash:q4"),
        ] {
            assert!(parse(vec![flag.into(), id.into()]).is_err(), "{id}");
        }
        assert!(parse(vec!["--model".into(), "deepseek/deepseek-v4-pro".into()]).is_ok());
    }

    #[test]
    fn arguments_reject_overrides_and_invalid_amounts() {
        for id in [
            "../x",
            "a/b/c",
            "openrouter/auto",
            "vapor/auto",
            "z/y:online",
            "lab/\u{1b}[3m",
        ] {
            assert!(parse(vec!["--model".into(), id.into()]).is_err());
        }
        assert_eq!(
            parse(vec!["budget".into(), "0.25".into()]).unwrap(),
            Action::Budget(Usd::budget("0.25"))
        );
        for invalid in ["0", "1.999", "-1", "NaN"] {
            assert!(parse(vec!["budget".into(), invalid.into()]).is_err());
        }
    }
    #[test]
    fn retired_routing_flags_say_how_to_name_a_model() {
        for args in [
            "--choice light",
            "--min-terminal-score 57",
            "benchmarks",
            "benchmarks --json",
            "setup auto --min-terminal-score 57",
        ] {
            let args = args.split(' ').map(String::from).collect();
            assert_eq!(parse(args), Err(GONE.to_owned()));
        }
    }

    #[test]
    fn session_automation_flags_parse_and_resolve_with_vapor_settings() {
        assert_eq!(
            parse(vec!["--auto".into()]).unwrap(),
            Action::Start {
                model: None,
                openrouter: false,
                flags: LaunchFlags {
                    approvals: Some(ApprovalMode::Auto),
                    no_auto_approve: false,
                    no_auto_continue: false,
                    zdr: true,
                },
            }
        );
        assert_eq!(
            parse(vec![
                "--model".into(),
                "a/b".into(),
                "--no-zdr".into(),
                "--approvals".into(),
                "review".into(),
                "--no-auto-continue".into(),
            ])
            .unwrap(),
            Action::Start {
                model: Some("a/b".into()),
                openrouter: true,
                flags: LaunchFlags {
                    approvals: Some(ApprovalMode::Review),
                    no_auto_approve: false,
                    no_auto_continue: true,
                    zdr: false,
                },
            }
        );
        assert_eq!(
            parse(vec!["--local".into(), "--no-auto-approve".into()]).unwrap(),
            Action::Local {
                model: None,
                flags: LaunchFlags {
                    approvals: Some(ApprovalMode::Off),
                    no_auto_approve: true,
                    no_auto_continue: false,
                    zdr: true,
                },
            }
        );
        // Models search and filter flags parse cleanly.
        assert_eq!(
            parse(vec![
                "models".into(),
                "glm".into(),
                "--max-price".into(),
                "5".into(),
                "--min-bench".into(),
                "40".into(),
                "--open-weight".into(),
                "--no-zdr".into(),
            ])
            .unwrap(),
            Action::Models {
                filter: SearchFilter {
                    query: Some("glm".into()),
                    zdr_only: false,
                    default_price_cap: false,
                    max_output: Usd::per_million_limit("5"),
                    min_bench: Some(40),
                    open_weight_only: true,
                    ..SearchFilter::default()
                },
            }
        );
        // Trailing-dot price limits are rejected while whitespace around $ is accepted.
        assert!(parse(vec!["models".into(), "--max-price".into(), "15.".into()]).is_err());
        assert!(parse(vec!["models".into(), "--max-price".into(), " $5".into()]).is_ok());
        for bad in [
            vec!["login", "--auto"],
            vec!["usage", "--no-auto-continue"],
            vec!["--local", "--no-zdr"],
            vec!["models", "--max-price"],
            vec!["models", "--min-bench", "101"],
            vec!["--approvals"],
            vec!["--approvals", "--model", "a/b"],
        ] {
            assert!(
                parse(bad.into_iter().map(String::from).collect()).is_err(),
                "expected error"
            );
        }

        // Default with empty home: Vapor defaults to auto mode + continuation on.
        let home = tempfile::tempdir().unwrap();
        let default = resolve_policy(Some(home.path()), |_| None, LaunchFlags::default(), None);
        assert_eq!(default.approval_mode, ApprovalMode::Auto);
        assert!(default.automation.auto_approve && default.automation.continue_turns);

        // Saved Vapor settings disable approvals and continuation.
        let config_dir = home.path().join(".config/vapor");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("approvals.json"), r#"{"mode":"off"}"#).unwrap();
        std::fs::write(
            config_dir.join("settings.json"),
            r#"{"continue-turns":false}"#,
        )
        .unwrap();
        let from_files = resolve_policy(Some(home.path()), |_| None, LaunchFlags::default(), None);
        assert_eq!(from_files.approval_mode, ApprovalMode::Off);
        assert!(!from_files.automation.auto_approve && !from_files.automation.continue_turns);

        // Explicit --auto re-enables auto approvals for this session.
        let explicit = resolve_policy(
            Some(home.path()),
            |_| None,
            LaunchFlags {
                approvals: Some(ApprovalMode::Auto),
                ..Default::default()
            },
            None,
        );
        assert_eq!(explicit.approval_mode, ApprovalMode::Auto);
        assert!(explicit.automation.auto_approve && !explicit.automation.continue_turns);

        // Reopened sessions never widen saved restrictions and fail closed on
        // missing, legacy, or unrecognized saved options.
        let reopened = resolve_policy(
            None,
            |_| None,
            LaunchFlags::default(),
            Some(&json!({"permissions":"off","retries":false})),
        );
        assert_eq!(reopened.approval_mode, ApprovalMode::Off);
        assert!(!reopened.automation.auto_approve && !reopened.automation.continue_turns);

        let no_copy_off = resolve_policy(
            None,
            |_| None,
            LaunchFlags::default(),
            Some(&json!({"permissions":"no-copy:off","retries":true})),
        );
        assert_eq!(no_copy_off.approval_mode, ApprovalMode::Off);
        assert!(!no_copy_off.automation.auto_approve && no_copy_off.automation.continue_turns);

        let fixed_review = resolve_policy(
            None,
            |_| None,
            LaunchFlags::default(),
            Some(&json!({"permissions":"fixed-review","retries":true})),
        );
        assert_eq!(fixed_review.approval_mode, ApprovalMode::Review);
        assert!(!fixed_review.automation.auto_approve && fixed_review.automation.continue_turns);

        for malformed in [
            json!({"permissions":"future-mode","retries":true}),
            json!({"permissions":123,"retries":true}),
            json!({"retries":true}),
            json!({"permissions":"auto"}),
            json!({"permissions":"auto","retries":"yes"}),
        ] {
            let restricted =
                resolve_policy(None, |_| None, LaunchFlags::default(), Some(&malformed));
            if malformed["permissions"] == "auto" {
                assert_eq!(restricted.approval_mode, ApprovalMode::Auto, "{malformed}");
                assert!(!restricted.automation.continue_turns, "{malformed}");
            } else {
                assert_eq!(restricted.approval_mode, ApprovalMode::Off, "{malformed}");
                assert!(!restricted.automation.auto_approve, "{malformed}");
            }
        }

        // Corrupt settings files fail closed.
        std::fs::write(config_dir.join("approvals.json"), "{").unwrap();
        std::fs::write(config_dir.join("settings.json"), "{").unwrap();
        let corrupt = resolve_policy(Some(home.path()), |_| None, LaunchFlags::default(), None);
        assert_eq!(corrupt.approval_mode, ApprovalMode::Off);
        assert!(!corrupt.automation.auto_approve && !corrupt.automation.continue_turns);
    }

    #[test]
    fn choosing_requires_a_visible_number_or_full_id() {
        let ids: Vec<_> = (0..12).map(|i| format!("lab/model-{i}")).collect();
        for (keys, expected) in [
            (vec![">", "1"], Some("lab/model-8")),
            (vec![">", "<", "1"], Some("lab/model-0")),
            (vec!["no-match", "/", "MODEL-11", "1"], Some("lab/model-11")),
            (vec!["lab/model-10"], Some("lab/model-10")),
            (vec!["0", ""], None),
            (vec![""], None),
        ] {
            let mut iter = keys.into_iter();
            assert_eq!(
                choose(&ids, |_| Ok(iter.next().unwrap().into())).unwrap(),
                expected
            );
        }
    }
}
