// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Personal OpenCode sessions. The funding source never joins the subscription
//! pool. The pinned client receives a session-only loopback capability.

mod account;
mod api;
mod assist;
mod benchmark_view;
mod broker;
mod checkout;
mod install;
mod local;
mod login;
mod loopback;
mod prompt;
mod wallet;

use account::{Account, print_ledger};
use api::Router;
use broker::{Cloud, Running, Target};
use prompt::ask;
use serde_json::json;
use std::io::{self, IsTerminal};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use vapor_os::{paths::Platform, private_file, secrets};
use vapor_proto::dispatch::ModelChoice;
use vapor_providers::opencode::{
    allowance::Usd,
    request::Review,
    routing::{AUTO, CONTEXT, Catalog, DEFAULTS, OUTPUT, valid_model},
};
use wallet::Wallet;

pub(super) const CHILD: &str = "VAPOR_OPENCODE_CHILD";
const USAGE: &str = "usage: vapor opencode [--auto | --choice <tier> | --min-terminal-score <percent> | --model <organization/model> | --local [model] | status [--json] | benchmarks [--json] | setup [login|auto|credits|local|--json] | install | login | logout | models [--all] | usage | credits | budget <USD|off> | resolve]";
const POLICY: &str = include_str!("opencode/policy.json");

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Status { json: bool },
    Benchmarks { json: bool },
    Setup(assist::Page),
    Handoff(assist::Source),
    Install,
    Login,
    Logout,
    Models { all: bool },
    Usage,
    Credits,
    Budget(Option<Usd>),
    Resolve,
    Start(Option<String>),
    Auto(AutoSelection),
    Local(Option<String>),
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AutoSelection {
    Tier(ModelChoice),
    TerminalScore(u8),
}

impl AutoSelection {
    fn check(self) -> Result<(), String> {
        match self {
            Self::Tier(tier)
                if tier != ModelChoice::Auto && !DEFAULTS.iter().any(|m| m.tier == tier) =>
            {
                Err(format!(
                    "No open-weight defaults in {tier:?}. Run vapor opencode status to see the available tiers."
                ))
            }
            Self::TerminalScore(percent)
                if !DEFAULTS.iter().any(|model| {
                    model
                        .terminal_bench()
                        .is_some_and(|run| run.meets_minimum(percent))
                }) =>
            {
                Err(format!(
                    "No bundled Terminal-Bench result reaches {percent}%. Run vapor opencode benchmarks to compare scores."
                ))
            }
            _ => Ok(()),
        }
    }

    fn filter(self, catalog: Catalog) -> Result<Catalog, String> {
        match self {
            Self::Tier(tier) => Ok(catalog.for_choice(tier)),
            Self::TerminalScore(percent) => {
                let eligible = catalog.for_terminal_score(percent);
                if eligible.automatic().next().is_none() {
                    return Err(format!(
                        "No available model meets the {percent}% Terminal-Bench minimum. Run vapor opencode models to check availability."
                    ));
                }
                Ok(eligible)
            }
        }
    }
}

fn terminal_score(raw: &str) -> Result<u8, String> {
    raw.parse::<u8>()
        .ok()
        .filter(|n| *n <= 100 && raw.len() <= 3 && raw.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| "Enter a whole Terminal-Bench percent from 0 through 100.".into())
}

pub(super) fn parse(args: Vec<String>) -> Result<Action, String> {
    let action = match args.as_slice() {
        [] => Action::Start(None),
        [op] => match op.as_str() {
            "status" => Action::Status { json: false },
            "benchmarks" => Action::Benchmarks { json: false },
            "setup" => Action::Setup(assist::Page::Connect),
            "install" => Action::Install,
            "login" => Action::Login,
            "logout" => Action::Logout,
            "models" => Action::Models { all: false },
            "usage" => Action::Usage,
            "credits" => Action::Credits,
            "resolve" => Action::Resolve,
            "--auto" => Action::Auto(AutoSelection::Tier(ModelChoice::Auto)),
            "--local" => Action::Local(None),
            "--help" | "-h" => Action::Help,
            _ => return Err(USAGE.into()),
        },
        [cmd, flag] if cmd == "status" && flag == "--json" => Action::Status { json: true },
        [cmd, flag] if cmd == "benchmarks" && flag == "--json" => Action::Benchmarks { json: true },
        [cmd, flag] if cmd == "models" && flag == "--all" => Action::Models { all: true },
        [flag, percent] if flag == "--min-terminal-score" => {
            Action::Auto(AutoSelection::TerminalScore(terminal_score(percent)?))
        }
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
        [cmd, page, flag, percent]
            if cmd == "setup" && page == "auto" && flag == "--min-terminal-score" =>
        {
            Action::Setup(assist::Page::BenchmarkedAuto(terminal_score(percent)?))
        }
        [cmd, page] if cmd == "setup" => Action::Setup(match page.as_str() {
            "login" => assist::Page::Login,
            "auto" => assist::Page::Auto,
            "credits" => assist::Page::Credits,
            "local" => assist::Page::Local,
            _ => return Err(USAGE.into()),
        }),
        [flag, tier] if flag == "--choice" => {
            Action::Auto(AutoSelection::Tier(match tier.as_str() {
                "auto" => ModelChoice::Auto,
                "light" => ModelChoice::Light,
                "standard" => ModelChoice::Standard,
                "frontier" => ModelChoice::Frontier,
                _ => return Err(USAGE.into()),
            }))
        }
        [flag, id] if flag == "--model" && valid_model(id) => Action::Start(Some(id.clone())),
        [flag, id] if flag == "--local" && local::valid(id) => Action::Local(Some(id.clone())),
        [cmd, amount] if cmd == "budget" => Action::Budget(account::amount(amount)?),
        _ => return Err(USAGE.into()),
    };
    Ok(action)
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

struct Profile {
    root: PathBuf,
    binary: PathBuf,
}

impl Profile {
    // spec[impl harness.credentials.untouched]
    fn launch(&self, target: &Target, address: SocketAddr, token: &str) -> Command {
        let (provider, base, context) = match target {
            Target::Cloud(_) => ("openrouter", "api/v1", CONTEXT),
            Target::Local(device) => ("ollama", "v1", device.context),
        };
        // A replacement authorization gets fresh conversations and caches.
        // Switching models on the same connection preserves the profile.
        let mut store = self.root.join(provider);
        if let Target::Cloud(cloud) = target {
            store.push(cloud.login.id());
        }
        let id = target.model();
        let name = if id == AUTO { "Vapor Auto" } else { id };
        let mut config: serde_json::Value =
            serde_json::from_str(POLICY).expect("bundled OpenCode policy");
        config["model"] = format!("{provider}/{id}").into();
        config["agents"]["build"]["model"] = config["model"].clone();
        config["agents"]["build"]["steps"] = target.review().steps().into();
        config["enabled_providers"] = json!([provider]);
        config["provider"][provider] = json!({
            "options":{"baseURL":format!("http://{address}/{base}"),"apiKey":token},
            "models":{(id):{"name":name,"limit":{"context":context,"output":OUTPUT}}}
        });
        config["permissions"] = target.review().permissions();
        config["policies"][1]["resource"] = json!(provider);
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
            .env("OPENCODE_CONFIG_CONTENT", config.to_string())
            .arg("--standalone");
        cmd
    }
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

pub(super) fn available() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && install::release().is_ok()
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
    }))
}

fn describe(review: Review) {
    match review {
        Review::Supervised => eprintln!("Review edits, commands, and web access in OpenCode."),
        Review::ReadOnly => eprintln!("Read-only tools. Review each file request in OpenCode."),
    }
    eprintln!(
        "Up to {} model steps per prompt, including tool replies.",
        review.steps()
    );
    eprintln!("You approve tools. Vapor sends no follow-up prompts.");
}

async fn start_local(root: &Path, pin: Option<String>) -> Result<Option<Running>, String> {
    let Some(device) = local::select(pin.as_deref()).await? else {
        return Ok(None);
    };
    eprintln!(
        "Ollama · {}\nOpenCode sends prompts to Ollama on this computer.\nOpenRouter does not bill local requests.",
        device.weights.id
    );
    let target = Target::Local(device);
    eprintln!(
        "Folder · {:?}",
        std::env::current_dir().map_err(|e| e.to_string())?
    );
    describe(target.review());
    if !confirm("Start in this folder? [y/N]")? {
        return Ok(None);
    }
    let Some(profile) = profile(root, false)? else {
        return Ok(None);
    };
    broker::start(profile, target).await.map(Some)
}

enum Selection {
    Auto(AutoSelection),
    Choose,
    Pin(String),
}

async fn start_cloud(
    root: &Path,
    account: &Account,
    login: secrets::openrouter::Login,
    selection: Selection,
) -> Result<Option<Running>, String> {
    let router = account.router;
    let wallet = account.wallet.clone();
    let ledger = wallet.read()?;
    broker::ready(&ledger, login.id())?;
    let (catalog, usage, balance) = tokio::try_join!(
        router.catalog(&login),
        router.usage(&login),
        router.balance(&login)
    )?;
    let funds = broker::available(&ledger, usage, balance);
    let (catalog, pin) = match selection {
        Selection::Auto(choice) => {
            let eligible = choice.filter(catalog)?;
            if let AutoSelection::TerminalScore(percent) = choice {
                eprintln!("Auto requires a published Terminal-Bench score of at least {percent}%.");
            }
            (eligible, None)
        }
        Selection::Pin(id) => (catalog, Some(id)),
        Selection::Choose => {
            let Some(id) = account::choose_model(&catalog, model_query)? else {
                return Ok(None);
            };
            (catalog, Some(id))
        }
    };
    account::print_usage(usage, balance, &ledger);
    let (minimum, catalog) = match pin.as_deref() {
        Some(id) => {
            let offer = catalog.get(id).ok_or(
                "That model is unavailable. Run vapor opencode models --all for eligible IDs.",
            )?;
            account::print_offer(offer);
            (offer.maximum, catalog)
        }
        None => {
            let smallest = catalog
                .automatic()
                .map(|o| o.maximum)
                .min()
                .ok_or(account::NO_AUTO)?;
            account::preview(&catalog, funds);
            (smallest, catalog.auto_pool(funds))
        }
    };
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
    let target = Target::Cloud(Cloud {
        router,
        wallet,
        login,
        catalog,
        pin,
    });
    eprintln!(
        "Final charges can exceed the hold.\n\nOpenRouter bills per request.\nLinked providers can also bill you directly.\nPrompts and code can reach OpenRouter and its model hosts."
    );
    eprintln!(
        "Folder · {:?}",
        std::env::current_dir().map_err(|e| e.to_string())?
    );
    describe(target.review());
    let start = if target.model() == AUTO {
        "Start in this folder with any eligible Auto model? [y/N]"
    } else {
        "Start in this folder? [y/N]"
    };
    if !confirm(start)? {
        return Ok(None);
    }
    let Some(profile) = profile(root, false)? else {
        return Ok(None);
    };
    broker::start(profile, target).await.map(Some)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaidStart {
    Auto,
    Options,
}

async fn setup(root: &Path, account: &Account) -> Result<Option<Running>, String> {
    eprintln!(
        "You review tool requests in OpenCode.\nNo subscription rotation or automatic follow-ups.\n  l  Ollama · local models on this computer\n  o  OpenRouter Auto · paid per request\n  m  OpenRouter models, usage and credits\n  q  Cancel"
    );
    let start = loop {
        let Some(reply) = ask("Choose a source · Enter cancels")? else {
            return Ok(None);
        };
        match reply.to_ascii_lowercase().as_str() {
            "l" => return start_local(root, None).await,
            "o" => break PaidStart::Auto,
            "m" => break PaidStart::Options,
            "" | "q" => return Ok(None),
            _ => eprintln!(
                "Choose l for Ollama, o for paid Auto, m for OpenRouter options, or q to cancel."
            ),
        }
    };
    let Some(login) = account.login_or_connect().await? else {
        return Ok(None);
    };
    connected(root, account, login, start, checkout::open).await
}

async fn connected(
    root: &Path,
    account: &Account,
    login: secrets::openrouter::Login,
    start: PaidStart,
    mut open: impl FnMut() -> Result<(), String>,
) -> Result<Option<Running>, String> {
    use account::Next;
    let mut next = account.status(&login).await?;
    let auto = Selection::Auto(AutoSelection::Tier(ModelChoice::Auto));
    // Only an explicit Auto choice on a ready connection goes straight
    // to the model and folder review. Recovery never starts a session.
    if start == PaidStart::Auto && next == Next::Auto {
        return start_cloud(root, account, login, auto).await;
    }
    let mut opened_checkout = false;
    loop {
        let (primary, key) = match next {
            // A payment may still be processing. Lead with a refresh.
            Next::Fund if opened_checkout => ("Refresh balance · check before paying again", "u"),
            Next::Fund => ("Add credits · private checkout", "c"),
            Next::Review => ("Review pending charges", "r"),
            Next::Refresh => ("Refresh usage · spending limit reached", "u"),
            Next::Auto => ("Auto · match the model to the work", "a"),
        };
        eprintln!("\n  {key}      {primary}");
        if next == Next::Review {
            eprintln!("  u      Refresh usage");
        } else {
            eprintln!("  m      Pin an Auto default\n  v      Compare benchmarks");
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
            "a" if next == Next::Auto => return start_cloud(root, account, login, auto).await,
            "v" if next != Next::Review => {
                eprint!("{}", benchmark_view::text());
                continue;
            }
            "m" if next != Next::Review => {
                return start_cloud(root, account, login, Selection::Choose).await;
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

pub(super) async fn prepare_tui() -> Option<Running> {
    eprintln!("Starting OpenCode closes this workspace.\nCancel to keep your draft.");
    match personal(Action::Start(None)).await {
        Ok(running) => running,
        Err(message) => {
            eprintln!("{message}");
            let _ = ask("Press Enter to return to Vapor.");
            None
        }
    }
}

pub(super) async fn finish(running: Option<Running>) -> Result<i32, String> {
    match running {
        Some(client) => broker::run(client).await,
        None => Ok(0),
    }
}

pub(super) async fn run(action: Action) -> Result<i32, String> {
    // Only bundled information is available without a supported host.
    if !matches!(action, Action::Help | Action::Benchmarks { .. }) {
        install::require_host(Platform::current())?;
    }
    if action == Action::Help {
        println!(
            "{USAGE}
On macOS or Linux, run vapor opencode for guided setup.
Choose l for local Ollama, o for paid Auto or m for OpenRouter options.
OpenRouter bills per request.
You review tools in OpenCode. These sessions run outside the subscription pool.
  status       Check installation and OpenRouter setup offline, with --json
  setup local  Let the person choose an Ollama model in a separate terminal
  setup        Install OpenCode and offer OpenRouter sign-in
  setup PAGE   Open login, auto, or credits for the person to review
  setup auto --min-terminal-score <percent>   Preview Auto with a minimum score
  setup --json         Request the source chooser from a local app
  setup local --json   Request the Ollama terminal from a local app
  setup auto --json    Request the paid OpenRouter terminal from a local app
  benchmarks   Compare published scores, with --json for agents
  --auto       Choose an open-weight model for each OpenRouter request
  --choice TIER   Limit Auto to light, standard, or frontier
  --min-terminal-score <percent>   Set a minimum published Terminal-Bench score for Auto
  models       List available OpenRouter Auto IDs, one per line
  models --all Show eligible IDs, tool limits, and holds for this connection
  --model ID   Pin an eligible open-weight model by ID
  --local [ID] Choose installed Ollama weights or pin one by ID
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
        Action::Status { json } => return assist::status(json),
        Action::Benchmarks { json } => return Ok(benchmark_view::show(json)),
        Action::Setup(page) => return assist::setup(page),
        Action::Handoff(source) => return assist::handoff(source),
        Action::Install => {
            profile(&root()?, true)?;
            println!(
                "OpenCode {} is ready. Run vapor opencode.",
                install::VERSION
            );
            return Ok(0);
        }
        Action::Auto(choice) => choice.check()?,
        _ => (),
    }
    finish(personal(action).await?).await
}

async fn personal(action: Action) -> Result<Option<Running>, String> {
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
    let _ = secrets::protect_process();
    match action {
        Action::Help
        | Action::Status { .. }
        | Action::Benchmarks { .. }
        | Action::Setup(_)
        | Action::Handoff(_)
        | Action::Install => unreachable!(),
        Action::Local(id) => return start_local(root, id).await,
        Action::Start(None) => return setup(root, &account).await,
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
        | Action::Auto(_)
        | Action::Start(Some(_)) => {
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
                Action::Models { all } => {
                    let catalog = account.router.catalog(&login).await?;
                    account::print_models(&catalog, all, &mut io::stdout().lock())?;
                }
                Action::Usage => {
                    if account.status(&login).await? == account::Next::Fund {
                        eprintln!("Add credits with vapor opencode credits.");
                    }
                }
                Action::Credits => {
                    account.credits(&login, checkout::open).await?;
                }
                Action::Auto(choice) => {
                    return start_cloud(root, &account, login, Selection::Auto(choice)).await;
                }
                Action::Start(Some(id)) => {
                    return start_cloud(root, &account, login, Selection::Pin(id)).await;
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
            for extra in ["--auto", "--model", "--json", "draft"] {
                let mut more = argv.clone();
                more.push(extra.into());
                assert!(parse(more).is_err());
            }
        }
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
