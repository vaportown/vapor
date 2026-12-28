// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local open-weight model setup and management via Ollama on `127.0.0.1:11434`.

use crate::client;
use crate::onboarding::ollama;
use crate::shared::label;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_home::first_run::{LocalState, OllamaStatus, PullProgress};
use vapor_proto::settings::{LocalChoice, Saved, Setting, SummaryReaders};
use vapor_providers::opencode::local::{
    CURATED, DEFAULT_KEEP_ALIVE, OLLAMA_DOWNLOAD_URL, curated, fits_disk, fits_ram, format_gb,
    recommended, required_disk_bytes, validate_pull_tag,
};

const PERSON: &str =
    "Only you can manage local Ollama models from a terminal outside an agent session.";
const OLD_DAEMON: &str =
    "Vapor's service is older than this command. Restart it with `vapor daemon restart`.";

fn is_daemon_unreachable(err: &str) -> bool {
    err.contains("can't reach the daemon")
        || err.contains("Could not read the daemon's local token")
}

fn setup_settings_error(chosen: &str, err: String) -> String {
    if is_daemon_unreachable(&err) {
        format!(
            "Model `{chosen}` is ready in Ollama, but Vapor's daemon is not running. Start it with `vapor daemon start` and run `vapor local use {chosen} --hints --summaries`."
        )
    } else {
        err
    }
}

const HELP: &str = "\
Set up and manage local open models with Ollama.

USAGE:
  vapor local [status [--json]]
  vapor local setup [--model <tag>] [--yes]
  vapor local models [--json]
  vapor local pull <model>
  vapor local use <model> [--hints] [--summaries]
  vapor local warm [<model>]
  vapor local off

COMMANDS:
  status   Show Ollama status, host memory, free disk, installed models, and active settings
  setup    Walk through installing Ollama, pulling a model, saving it, and warming it up
  models   List curated open models with hardware fit and verified local Ollama models
  pull     Download an offline Ollama model with disk check and live progress
  use      Save an installed local model and optionally turn on question hints or local summaries
  warm     Load the named or active local model into Ollama memory (30m keep-alive)
  off      Turn off local question hints and local summaries, and unset the saved local model";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Status {
        json: bool,
    },
    Models {
        json: bool,
    },
    Pull {
        model: String,
    },
    Use {
        model: String,
        hints: bool,
        summaries: bool,
    },
    Warm {
        model: Option<String>,
    },
    Off,
    Setup {
        model: Option<String>,
        yes: bool,
    },
    Help,
}

pub(super) fn parse(args: Vec<String>) -> Result<Action, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] => Ok(Action::Status { json: false }),
        ["-h" | "--help" | "help"] => Ok(Action::Help),
        ["--json"] => Ok(Action::Status { json: true }),
        ["status"] => Ok(Action::Status { json: false }),
        ["status", "--json"] => Ok(Action::Status { json: true }),
        ["status", other, ..] => Err(format!(
            "unknown argument `{other}` for `vapor local status`"
        )),
        ["models"] => Ok(Action::Models { json: false }),
        ["models", "--json"] => Ok(Action::Models { json: true }),
        ["models", other, ..] => Err(format!(
            "unknown argument `{other}` for `vapor local models`"
        )),
        ["pull"] => Err("missing `<model>` for `vapor local pull`".into()),
        ["pull", tag] if !tag.starts_with('-') => {
            validate_pull_tag(tag).map_err(str::to_owned)?;
            Ok(Action::Pull {
                model: (*tag).to_owned(),
            })
        }
        ["pull", other, ..] if other.starts_with('-') => {
            Err(format!("unknown flag `{other}` for `vapor local pull`"))
        }
        ["pull", _, extra, ..] => Err(format!(
            "unexpected argument `{extra}` for `vapor local pull`"
        )),
        ["use", rest @ ..] => parse_use(rest),
        ["warm"] => Ok(Action::Warm { model: None }),
        ["warm", tag] if !tag.starts_with('-') => {
            validate_pull_tag(tag).map_err(str::to_owned)?;
            Ok(Action::Warm {
                model: Some((*tag).to_owned()),
            })
        }
        ["warm", other, ..] if other.starts_with('-') => {
            Err(format!("unknown flag `{other}` for `vapor local warm`"))
        }
        ["warm", _, extra, ..] => Err(format!(
            "unexpected argument `{extra}` for `vapor local warm`"
        )),
        ["off"] => Ok(Action::Off),
        ["off", other, ..] => Err(format!(
            "unexpected argument `{other}` for `vapor local off`"
        )),
        ["setup", rest @ ..] => parse_setup(rest),
        [other, ..] => Err(format!(
            "unknown `local` subcommand `{other}` (expected: status, setup, models, pull, use, warm, off)"
        )),
    }
}

fn parse_use(args: &[&str]) -> Result<Action, String> {
    let mut model: Option<String> = None;
    let mut hints = false;
    let mut summaries = false;
    for &arg in args {
        match arg {
            "--hints" if !hints => hints = true,
            "--hints" => return Err("duplicate flag `--hints` for `vapor local use`".into()),
            "--summaries" if !summaries => summaries = true,
            "--summaries" => {
                return Err("duplicate flag `--summaries` for `vapor local use`".into());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag `{other}` for `vapor local use`"));
            }
            other if model.is_none() => {
                validate_pull_tag(other).map_err(str::to_owned)?;
                model = Some(other.to_owned());
            }
            other => {
                return Err(format!(
                    "unexpected argument `{other}` for `vapor local use`"
                ));
            }
        }
    }
    let model = model.ok_or("missing `<model>` for `vapor local use`")?;
    Ok(Action::Use {
        model,
        hints,
        summaries,
    })
}

fn parse_setup(args: &[&str]) -> Result<Action, String> {
    let mut model: Option<String> = None;
    let mut yes = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if arg == "--yes" || arg == "-y" {
            if yes {
                return Err("duplicate flag `--yes` for `vapor local setup`".into());
            }
            yes = true;
        } else if arg == "--model" {
            if model.is_some() {
                return Err("duplicate flag `--model` for `vapor local setup`".into());
            }
            i += 1;
            let Some(&value) = args.get(i) else {
                return Err("flag `--model` requires a model tag".into());
            };
            if value.starts_with('-') {
                return Err("flag `--model` requires a model tag".into());
            }
            validate_pull_tag(value).map_err(str::to_owned)?;
            model = Some(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("--model=") {
            if model.is_some() {
                return Err("duplicate flag `--model` for `vapor local setup`".into());
            }
            validate_pull_tag(value).map_err(str::to_owned)?;
            model = Some(value.to_owned());
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag `{arg}` for `vapor local setup`"));
        } else {
            return Err(format!(
                "unexpected argument `{arg}` for `vapor local setup`"
            ));
        }
        i += 1;
    }
    Ok(Action::Setup { model, yes })
}

pub(super) async fn run(action: Action) -> Result<i32, String> {
    match action {
        Action::Help => {
            println!("{HELP}");
            Ok(0)
        }
        Action::Status { json } => run_status(json).await,
        Action::Models { json } => run_models(json).await,
        Action::Pull { model } => run_pull(&model).await,
        Action::Use {
            model,
            hints,
            summaries,
        } => run_use(&model, hints, summaries).await,
        Action::Warm { model } => run_warm(model).await,
        Action::Off => run_off().await,
        Action::Setup { model, yes } => run_setup(model, yes).await,
    }
}

fn format_ram(bytes: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    let gib = bytes as f64 / GIB;
    let rounded = gib.round();
    if (gib - rounded).abs() < 0.05 && rounded >= 1.0 {
        format!("{rounded:.0} GB")
    } else {
        format!("{gib:.1} GB")
    }
}

fn status_code(status: OllamaStatus) -> &'static str {
    match status {
        OllamaStatus::Checking => "checking",
        OllamaStatus::NotInstalled => "not_installed",
        OllamaStatus::Stopped => "stopped",
        OllamaStatus::Running => "running",
    }
}

fn status_label(status: OllamaStatus) -> &'static str {
    match status {
        OllamaStatus::Checking => "checking",
        OllamaStatus::NotInstalled => "not installed",
        OllamaStatus::Stopped => "stopped",
        OllamaStatus::Running => "running (127.0.0.1:11434)",
    }
}

fn on_off(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    }
}

struct ActiveConfig {
    active_model: Option<String>,
    question_hints: Option<bool>,
    local_summaries: Option<bool>,
    summarize_sessions: Option<bool>,
    daemon_reachable: bool,
}

async fn read_active_config(home: &Path) -> ActiveConfig {
    if client::require_person_context("Local models").is_err() {
        return ActiveConfig {
            active_model: None,
            question_hints: None,
            local_summaries: None,
            summarize_sessions: None,
            daemon_reachable: false,
        };
    }
    if let Ok(settings) = super::settings::fetch_settings().await {
        return ActiveConfig {
            active_model: settings.local_model.clone(),
            question_hints: settings.row(Setting::QuestionHints).map(|row| row.on),
            local_summaries: settings.row(Setting::LocalSummaries).map(|row| row.on),
            summarize_sessions: settings.row(Setting::SummarizeSessions).map(|row| row.on),
            daemon_reachable: true,
        };
    }
    let saved = std::fs::read_to_string(home.join(Saved::FILE))
        .ok()
        .and_then(|text| Saved::read(Some(&text)).ok());
    match saved {
        Some(saved) => ActiveConfig {
            active_model: saved.local_model.clone(),
            question_hints: saved.is_on(Setting::QuestionHints),
            local_summaries: saved.is_on(Setting::LocalSummaries),
            summarize_sessions: None,
            daemon_reachable: false,
        },
        None => ActiveConfig {
            active_model: None,
            question_hints: None,
            local_summaries: None,
            summarize_sessions: None,
            daemon_reachable: false,
        },
    }
}

async fn run_status(as_json: bool) -> Result<i32, String> {
    let home = vapor_os::paths::local_client_home().ok_or("HOME is not set.")?;
    let state = ollama::probe_local_at_async(&home, ollama::PORT).await;
    let rec = recommended(state.ram_bytes, state.free_disk_bytes);
    let active = read_active_config(&home).await;

    if as_json {
        let installed: Vec<_> = state
            .installed
            .iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "size_bytes": m.size_bytes,
                    "loaded": m.loaded,
                })
            })
            .collect();
        let output = json!({
            "version": 1,
            "ollama": status_code(state.status),
            "ram_bytes": state.ram_bytes,
            "free_disk_bytes": state.free_disk_bytes,
            "recommended_model": rec.map(|m| m.id),
            "active_model": active.active_model,
            "question_hints": active.question_hints,
            "local_summaries": active.local_summaries,
            "summarize_sessions": active.summarize_sessions,
            "daemon_reachable": active.daemon_reachable,
            "can_brew": state.can_brew,
            "installed": installed,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&output).map_err(|err| err.to_string())?
        );
        return Ok(0);
    }

    println!("{:<18} {}", "Ollama", status_label(state.status));
    if let Some(ram) = state.ram_bytes {
        println!("{:<18} {}", "Memory", format_ram(ram));
    }
    if let Some(free) = state.free_disk_bytes {
        println!("{:<18} {}", "Free disk", format_gb(free));
    }
    if let Some(model) = rec {
        println!(
            "{:<18} {} ({}, {})",
            "Recommended",
            model.id,
            model.title,
            format_gb(model.download_bytes)
        );
    }
    let active_display = active
        .active_model
        .as_deref()
        .map(label)
        .unwrap_or_else(|| "none".to_owned());
    println!("{:<18} {active_display}", "Active model");
    if active.question_hints.is_some() || active.local_summaries.is_some() {
        println!("{:<18} {}", "Question hints", on_off(active.question_hints));
        println!(
            "{:<18} {}",
            "Local summaries",
            on_off(active.local_summaries)
        );
    }
    match state.status {
        OllamaStatus::Running => {
            if state.installed.is_empty() {
                println!("{:<18} none", "Installed models");
                println!("Run `vapor local setup` to download and configure a local model.");
            } else {
                println!("\nInstalled models:");
                for model in &state.installed {
                    let loaded = if model.loaded { "  loaded" } else { "" };
                    println!(
                        "  {:<28} {:>8}{loaded}",
                        label(&model.id),
                        format_gb(model.size_bytes)
                    );
                }
            }
        }
        OllamaStatus::Stopped => {
            println!("Run `vapor local setup` to start Ollama and pick a model.");
        }
        OllamaStatus::NotInstalled | OllamaStatus::Checking => {
            println!("Run `vapor local setup` to install Ollama and download a model.");
        }
    }
    Ok(0)
}

async fn run_models(as_json: bool) -> Result<i32, String> {
    let home = vapor_os::paths::local_client_home().ok_or("HOME is not set.")?;
    let state = ollama::probe_local_at_async(&home, ollama::PORT).await;
    let rec_id = recommended(state.ram_bytes, state.free_disk_bytes).map(|m| m.id);

    if as_json {
        let curated_rows: Vec<_> = CURATED
            .iter()
            .map(|model| {
                let installed_entry = state.installed.iter().find(|m| m.id == model.id);
                json!({
                    "id": model.id,
                    "title": model.title,
                    "note": model.note,
                    "ram_label": model.ram_label,
                    "download_bytes": model.download_bytes,
                    "min_ram_bytes": model.min_ram_bytes,
                    "min_disk_bytes": model.min_disk_bytes,
                    "fits_ram": fits_ram(model, state.ram_bytes),
                    "fits_disk": fits_disk(model, state.free_disk_bytes),
                    "installed": installed_entry.is_some(),
                    "loaded": installed_entry.is_some_and(|m| m.loaded),
                    "recommended": rec_id == Some(model.id),
                })
            })
            .collect();
        let installed_rows: Vec<_> = state
            .installed
            .iter()
            .map(|model| {
                json!({
                    "id": model.id,
                    "size_bytes": model.size_bytes,
                    "loaded": model.loaded,
                    "curated": curated(&model.id).is_some(),
                })
            })
            .collect();
        let output = json!({
            "version": 1,
            "ollama": status_code(state.status),
            "ram_bytes": state.ram_bytes,
            "free_disk_bytes": state.free_disk_bytes,
            "recommended_model": rec_id,
            "curated": curated_rows,
            "installed": installed_rows,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&output).map_err(|err| err.to_string())?
        );
        return Ok(0);
    }

    println!("Curated open models:");
    for model in &CURATED {
        let installed_entry = state.installed.iter().find(|m| m.id == model.id);
        let mut tags = Vec::new();
        if rec_id == Some(model.id) {
            tags.push("recommended");
        }
        if let Some(entry) = installed_entry {
            tags.push(if entry.loaded { "loaded" } else { "installed" });
        }
        if fits_ram(model, state.ram_bytes) == Some(false) {
            tags.push("low RAM");
        }
        if fits_disk(model, state.free_disk_bytes) == Some(false) {
            tags.push("low disk");
        }
        let suffix = if tags.is_empty() {
            String::new()
        } else {
            format!("  [{}]", tags.join(", "))
        };
        println!(
            "  {:<24} {:>7}  {:<10}{suffix}",
            model.id,
            format_gb(model.download_bytes),
            model.ram_label,
        );
        println!("    {} ({})", model.title, model.note);
    }

    println!();
    match state.status {
        OllamaStatus::Running => {
            if state.installed.is_empty() {
                println!("Installed Ollama models: none");
            } else {
                println!("Installed Ollama models:");
                for model in &state.installed {
                    let loaded = if model.loaded { "  loaded" } else { "" };
                    println!(
                        "  {:<28} {:>8}{loaded}",
                        label(&model.id),
                        format_gb(model.size_bytes)
                    );
                }
            }
        }
        OllamaStatus::Stopped => {
            println!(
                "Installed Ollama models: Ollama is stopped. Run `vapor local setup` to start it."
            );
        }
        OllamaStatus::NotInstalled | OllamaStatus::Checking => {
            println!(
                "Installed Ollama models: Ollama is not installed. Run `vapor local setup` to install it."
            );
        }
    }
    Ok(0)
}

struct ProgressPrinter {
    tag: String,
    tty: bool,
    last_status: String,
    last_bucket: Option<u64>,
    last_draw: Option<Instant>,
    drew_tty: bool,
}

impl ProgressPrinter {
    fn new(tag: &str, tty: bool) -> Self {
        Self {
            tag: tag.to_owned(),
            tty,
            last_status: String::new(),
            last_bucket: None,
            last_draw: None,
            drew_tty: false,
        }
    }

    fn update(&mut self, progress: &PullProgress) {
        let mut stderr = io::stderr().lock();
        if self.tty {
            let now = Instant::now();
            let status_changed = progress.status != self.last_status;
            let done = progress.total > 0 && progress.completed >= progress.total;
            let ready = self
                .last_draw
                .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(80));
            if !status_changed && !done && !ready {
                return;
            }
            self.last_draw = Some(now);
            self.last_status.clone_from(&progress.status);
            self.drew_tty = true;
            if progress.total > 0 {
                let pct = progress
                    .completed
                    .saturating_mul(100)
                    .checked_div(progress.total)
                    .unwrap_or(0)
                    .min(100);
                let filled = (pct as usize * 20) / 100;
                let empty = 20 - filled;
                let _ = write!(
                    stderr,
                    "\r\x1b[2K[{}{}] {pct:>3}%  {} / {}  {}",
                    "=".repeat(filled),
                    " ".repeat(empty),
                    format_gb(progress.completed),
                    format_gb(progress.total),
                    progress.status,
                );
            } else {
                let _ = write!(stderr, "\r\x1b[2K{}...", progress.status);
            }
            let _ = stderr.flush();
        } else if progress.total > 0 {
            let pct = progress
                .completed
                .saturating_mul(100)
                .checked_div(progress.total)
                .unwrap_or(0)
                .min(100);
            let bucket = pct / 10;
            let status_changed = progress.status != self.last_status;
            if status_changed || self.last_bucket != Some(bucket) || pct == 100 {
                self.last_status.clone_from(&progress.status);
                self.last_bucket = Some(bucket);
                let _ = writeln!(
                    stderr,
                    "Downloading {}: {pct}% ({} / {})  {}",
                    self.tag,
                    format_gb(progress.completed),
                    format_gb(progress.total),
                    progress.status
                );
            }
        } else if progress.status != self.last_status {
            self.last_status.clone_from(&progress.status);
            let _ = writeln!(stderr, "{}: {}", self.tag, progress.status);
        }
    }

    fn finish(&mut self, ok: bool) {
        if self.drew_tty {
            let mut stderr = io::stderr().lock();
            if ok {
                let _ = write!(stderr, "\r\x1b[2K");
            } else {
                let _ = writeln!(stderr);
            }
            let _ = stderr.flush();
            self.drew_tty = false;
        }
    }
}

async fn pull_with_progress(home: &Path, model: &str) -> Result<(), String> {
    let mut printer = ProgressPrinter::new(model, io::stderr().is_terminal());
    let result = ollama::pull_model_stream(
        home,
        ollama::PORT,
        model,
        |progress| {
            printer.update(&progress);
            true
        },
        async {
            let _ = tokio::signal::ctrl_c().await;
        },
    )
    .await;
    printer.finish(result.is_ok());
    result
}

async fn run_pull(model: &str) -> Result<i32, String> {
    client::require_person_context("Local models").map_err(|_| PERSON)?;
    vapor_providers::connections::allow_subscriptions()?;
    validate_pull_tag(model).map_err(str::to_owned)?;
    let home = vapor_os::paths::local_client_home().ok_or("HOME is not set.")?;
    pull_with_progress(&home, model).await?;
    println!("Pulled {model}.");
    println!("Run `vapor local use {model}` to select it.");
    Ok(0)
}

async fn run_use(model: &str, hints: bool, summaries: bool) -> Result<i32, String> {
    run_use_at(ollama::PORT, model, hints, summaries).await
}

async fn run_use_at(
    ollama_port: u16,
    model: &str,
    hints: bool,
    summaries: bool,
) -> Result<i32, String> {
    client::require_person_context("Local models").map_err(|_| PERSON)?;
    vapor_providers::connections::allow_subscriptions()?;
    validate_pull_tag(model).map_err(str::to_owned)?;
    super::settings::fetch_settings().await?;
    match ollama::verify_installed_offline_at_async(ollama_port, model, Duration::from_secs(2))
        .await
    {
        Ok(_) => {}
        Err(err) if err.starts_with("Cannot reach Ollama on ") => {
            eprintln!(
                "Ollama is not running on 127.0.0.1:{ollama_port}; skipping installation check."
            );
        }
        Err(err) => return Err(err),
    }
    let mut to = BTreeMap::new();
    if hints {
        to.insert(Setting::QuestionHints, true);
    }
    if summaries {
        to.insert(Setting::LocalSummaries, true);
    }
    let updated =
        super::settings::apply_home_set(to, None, Some(LocalChoice::Use(model.to_owned()))).await?;
    if updated.local_model.as_deref() != Some(model) {
        return Err(OLD_DAEMON.into());
    }
    println!("Local model set to {model}.");
    if hints {
        println!("Local question hints: on");
    }
    if summaries {
        println!("Local session summaries: on");
        if updated
            .row(Setting::SummarizeSessions)
            .is_some_and(|row| !row.on)
        {
            println!(
                "Automatic session summaries are off. Run `vapor settings summarize-sessions on` to turn them on."
            );
        }
    }
    Ok(0)
}

async fn run_warm(model: Option<String>) -> Result<i32, String> {
    client::require_person_context("Local models").map_err(|_| PERSON)?;
    vapor_providers::connections::allow_subscriptions()?;
    let tag = match model {
        Some(tag) => {
            validate_pull_tag(&tag).map_err(str::to_owned)?;
            tag
        }
        None => {
            let settings = super::settings::fetch_settings().await?;
            settings.local_model.ok_or(
                "No local model is configured. Run `vapor local setup` or pass a model name to `vapor local warm <model>`.",
            )?
        }
    };
    eprintln!("Warming {tag} in local Ollama (keep-alive {DEFAULT_KEEP_ALIVE})...");
    ollama::warm_model_at_async(ollama::PORT, &tag).await?;
    println!("Loaded {tag} in local Ollama.");
    Ok(0)
}

async fn run_off() -> Result<i32, String> {
    client::require_person_context("Local models").map_err(|_| PERSON)?;
    super::settings::fetch_settings().await?;
    let mut to = BTreeMap::new();
    to.insert(Setting::QuestionHints, false);
    to.insert(Setting::LocalSummaries, false);
    let updated = super::settings::apply_home_set(to, None, Some(LocalChoice::Clear)).await?;
    if updated.local_model.is_some() {
        return Err(OLD_DAEMON.into());
    }
    println!(
        "Turned off local question hints and local session summaries, and unset the saved local model."
    );
    Ok(0)
}

fn prompt_yes_no(
    input: &mut impl BufRead,
    out: &mut impl Write,
    question: &str,
    default_yes: bool,
) -> Result<bool, String> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    loop {
        write!(out, "{question} {hint} ")
            .and_then(|()| out.flush())
            .map_err(|_| "Setup interrupted.")?;
        let mut line = String::new();
        let read = input
            .read_line(&mut line)
            .map_err(|_| "Setup interrupted.")?;
        if read == 0 {
            return Err("Setup interrupted.".into());
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(default_yes),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => {
                let _ = writeln!(out, "Enter y or n.");
            }
        }
    }
}

fn prompt_model_choice(
    input: &mut impl BufRead,
    out: &mut impl Write,
    state: &LocalState,
) -> Result<Option<String>, String> {
    let rec_id = recommended(state.ram_bytes, state.free_disk_bytes).map(|m| m.id);
    let mut options: Vec<String> = CURATED.iter().map(|m| m.id.to_owned()).collect();
    for installed in &state.installed {
        if !options.contains(&installed.id) {
            options.push(installed.id.clone());
        }
    }
    let default_index = rec_id
        .and_then(|id| options.iter().position(|entry| entry == id))
        .or_else(|| {
            state
                .installed
                .first()
                .and_then(|m| options.iter().position(|entry| entry == &m.id))
        })
        .unwrap_or(CURATED.len().saturating_sub(1));

    let _ = writeln!(out, "\nAvailable local models:");
    for (idx, id) in options.iter().enumerate() {
        let installed_entry = state.installed.iter().find(|m| &m.id == id);
        if let Some(model) = curated(id) {
            let mut tags = Vec::new();
            if rec_id == Some(model.id) {
                tags.push("recommended");
            }
            if installed_entry.is_some() {
                tags.push("installed");
            }
            if fits_ram(model, state.ram_bytes) == Some(false) {
                tags.push("low RAM");
            }
            if fits_disk(model, state.free_disk_bytes) == Some(false) {
                tags.push("low disk");
            }
            let suffix = if tags.is_empty() {
                String::new()
            } else {
                format!("  [{}]", tags.join(", "))
            };
            let _ = writeln!(
                out,
                "  {}  {:<24} {:>7}  {:<10}{suffix}",
                idx + 1,
                model.id,
                format_gb(model.download_bytes),
                model.ram_label,
            );
            let _ = writeln!(out, "     {} ({})", model.title, model.note);
        } else {
            let size = installed_entry
                .map(|m| format_gb(m.size_bytes))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  {}  {:<24} {size:>7}  [installed]",
                idx + 1,
                label(id),
            );
        }
    }

    loop {
        write!(
            out,
            "\nChoose a model [1-{}, default {}, or type an Ollama tag, q cancels]: ",
            options.len(),
            default_index + 1
        )
        .and_then(|()| out.flush())
        .map_err(|_| "Setup interrupted.")?;
        let mut line = String::new();
        let read = input
            .read_line(&mut line)
            .map_err(|_| "Setup interrupted.")?;
        if read == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(Some(options[default_index].clone()));
        }
        if matches!(trimmed.to_ascii_lowercase().as_str(), "q" | "quit") {
            return Ok(None);
        }
        if let Ok(number) = trimmed.parse::<usize>()
            && let Some(idx) = number.checked_sub(1)
            && let Some(choice) = options.get(idx)
        {
            return Ok(Some(choice.clone()));
        }
        match validate_pull_tag(trimmed) {
            Ok(tag) => return Ok(Some(tag.to_owned())),
            Err(err) => {
                let _ = writeln!(out, "{err}");
            }
        }
    }
}

fn prompt_summarize_sessions(
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<bool, String> {
    let _ = writeln!(out, "{}", SummaryReaders::Claude.notice());
    prompt_yes_no(
        input,
        out,
        "Automatic session summaries are off. Turn on `summarize-sessions` too?",
        false,
    )
}

async fn run_setup(requested_model: Option<String>, yes: bool) -> Result<i32, String> {
    client::require_person_context("Local models").map_err(|_| PERSON)?;
    vapor_providers::connections::allow_subscriptions()?;
    if !yes && !io::stdin().is_terminal() {
        return Err(
            "Interactive setup requires a terminal. Pass `--yes` with `--model <tag>` to run non-interactively."
                .into(),
        );
    }
    let home = vapor_os::paths::local_client_home().ok_or("HOME is not set.")?;
    let mut state = ollama::probe_local_at_async(&home, ollama::PORT).await;

    let mut summary_parts = Vec::new();
    if let Some(ram) = state.ram_bytes {
        summary_parts.push(format!("{} memory", format_ram(ram)));
    }
    if let Some(free) = state.free_disk_bytes {
        summary_parts.push(format!("{} free disk", format_gb(free)));
    }
    if !summary_parts.is_empty() {
        println!("Host: {}", summary_parts.join(", "));
    }

    let stdin = io::stdin();
    let stderr = io::stderr();

    if state.status == OllamaStatus::NotInstalled {
        println!("Ollama runs open-weight models locally on 127.0.0.1:11434.");
        if state.can_brew {
            let install = if yes {
                true
            } else {
                let mut input = stdin.lock();
                let mut out = stderr.lock();
                prompt_yes_no(
                    &mut input,
                    &mut out,
                    "Install Ollama with Homebrew (`brew install ollama`)?",
                    true,
                )?
            };
            if !install {
                println!(
                    "Download Ollama from {OLLAMA_DOWNLOAD_URL}, then run `vapor local setup` again."
                );
                return Ok(0);
            }
            eprintln!("Installing Ollama with Homebrew...");
            tokio::task::spawn_blocking(ollama::install_with_brew)
                .await
                .map_err(|err| format!("Homebrew install task failed: {err}"))??;
        } else {
            println!(
                "Download Ollama from {OLLAMA_DOWNLOAD_URL}, then run `vapor local setup` again."
            );
            return Ok(0);
        }
    }

    if state.status != OllamaStatus::Running {
        eprintln!("Starting Ollama...");
        ollama::start_ollama_at_async(ollama::PORT).await?;
        state = ollama::probe_local_at_async(&home, ollama::PORT).await;
    }

    let chosen = if let Some(tag) = requested_model {
        tag
    } else if yes {
        CURATED
            .iter()
            .find(|model| state.installed.iter().any(|entry| entry.id == model.id))
            .map(|model| model.id.to_owned())
            .or_else(|| {
                recommended(state.ram_bytes, state.free_disk_bytes)
                    .map(|model| model.id.to_owned())
            })
            .or_else(|| state.installed.first().map(|entry| entry.id.clone()))
            .ok_or(
                "No curated model fits the detected memory and disk space. Pass `--model <tag>` to choose one explicitly.",
            )?
    } else {
        let mut input = stdin.lock();
        let mut out = stderr.lock();
        let Some(tag) = prompt_model_choice(&mut input, &mut out, &state)? else {
            println!("Setup cancelled.");
            return Ok(0);
        };
        tag
    };

    let already_installed = state.installed.iter().any(|entry| entry.id == chosen);
    if !already_installed {
        let needed = required_disk_bytes(&chosen);
        if let Some(free) = state.free_disk_bytes
            && free < needed
        {
            return Err(format!(
                "Not enough free disk space to download {chosen}. Need {}, but only {} is available.",
                format_gb(needed),
                format_gb(free),
            ));
        }
        let download_prompt = match curated(&chosen) {
            Some(model) => format!("Download {chosen} ({})?", format_gb(model.download_bytes)),
            None => format!("Download {chosen} from Ollama?"),
        };
        let proceed = if yes {
            true
        } else {
            let mut input = stdin.lock();
            let mut out = stderr.lock();
            prompt_yes_no(&mut input, &mut out, &download_prompt, true)?
        };
        if !proceed {
            println!("Skipped download. Run `vapor local pull {chosen}` when ready.");
            return Ok(0);
        }
        pull_with_progress(&home, &chosen).await?;
        println!("Pulled {chosen}.");
    } else {
        println!("Using installed model {chosen}.");
    }

    ollama::verify_installed_offline_at_async(ollama::PORT, &chosen, Duration::from_secs(2))
        .await?;

    let current = super::settings::fetch_settings()
        .await
        .map_err(|err| setup_settings_error(&chosen, err))?;

    let (enable_hints, enable_local_summaries, enable_cloud_summaries) = if yes {
        (true, true, false)
    } else {
        let mut input = stdin.lock();
        let mut out = stderr.lock();
        let hints = prompt_yes_no(
            &mut input,
            &mut out,
            "Turn on local question hints using this model?",
            true,
        )?;
        let local_summaries = prompt_yes_no(
            &mut input,
            &mut out,
            "Turn on local session summaries (uses your local model first at zero plan cost)?",
            true,
        )?;
        let summaries_off = current
            .row(Setting::SummarizeSessions)
            .is_some_and(|row| !row.on);
        let enable_master = if local_summaries && summaries_off {
            prompt_summarize_sessions(&mut input, &mut out)?
        } else {
            false
        };
        (hints, local_summaries, enable_master)
    };

    let mut to = BTreeMap::new();
    to.insert(Setting::QuestionHints, enable_hints);
    to.insert(Setting::LocalSummaries, enable_local_summaries);
    if enable_cloud_summaries {
        to.insert(Setting::SummarizeSessions, true);
    }
    let updated =
        super::settings::apply_home_set(to, None, Some(LocalChoice::Use(chosen.clone()))).await?;
    if updated.local_model.as_deref() != Some(chosen.as_str()) {
        return Err(OLD_DAEMON.into());
    }

    println!("Saved local model: {chosen}");
    if enable_local_summaries
        && updated
            .row(Setting::SummarizeSessions)
            .is_some_and(|row| !row.on)
    {
        println!(
            "Automatic session summaries are off. Run `vapor settings summarize-sessions on` to turn them on."
        );
    }

    eprintln!("Warming {chosen} in local Ollama (keep-alive {DEFAULT_KEEP_ALIVE})...");
    ollama::warm_model_at_async(ollama::PORT, &chosen)
        .await
        .map_err(|err| format!("Saved {chosen}, but warm-up failed: {err}"))?;
    println!("Ready. {chosen} is saved and loaded in local Ollama.");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_home::first_run::LocalModelInfo;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_all_subcommands_and_flags() {
        assert_eq!(parse(words(&[])), Ok(Action::Status { json: false }));
        assert_eq!(parse(words(&["--json"])), Ok(Action::Status { json: true }));
        assert_eq!(
            parse(words(&["status"])),
            Ok(Action::Status { json: false })
        );
        assert_eq!(
            parse(words(&["status", "--json"])),
            Ok(Action::Status { json: true })
        );
        assert_eq!(
            parse(words(&["models"])),
            Ok(Action::Models { json: false })
        );
        assert_eq!(
            parse(words(&["models", "--json"])),
            Ok(Action::Models { json: true })
        );
        assert_eq!(
            parse(words(&["pull", "muse-glimmer-1.5:30b"])),
            Ok(Action::Pull {
                model: "muse-glimmer-1.5:30b".into()
            })
        );
        assert_eq!(
            parse(words(&["use", "qwen3.5:9b"])),
            Ok(Action::Use {
                model: "qwen3.5:9b".into(),
                hints: false,
                summaries: false,
            })
        );
        assert_eq!(
            parse(words(&["use", "--hints", "qwen3.5:9b", "--summaries"])),
            Ok(Action::Use {
                model: "qwen3.5:9b".into(),
                hints: true,
                summaries: true,
            })
        );
        assert_eq!(parse(words(&["warm"])), Ok(Action::Warm { model: None }));
        assert_eq!(
            parse(words(&["warm", "qwen3.5:4b"])),
            Ok(Action::Warm {
                model: Some("qwen3.5:4b".into())
            })
        );
        assert_eq!(parse(words(&["off"])), Ok(Action::Off));
        assert_eq!(
            parse(words(&["setup"])),
            Ok(Action::Setup {
                model: None,
                yes: false
            })
        );
        assert_eq!(
            parse(words(&["setup", "--model", "qwen3.5:9b", "--yes"])),
            Ok(Action::Setup {
                model: Some("qwen3.5:9b".into()),
                yes: true
            })
        );
        assert_eq!(
            parse(words(&["setup", "--model=qwen3.5:4b", "-y"])),
            Ok(Action::Setup {
                model: Some("qwen3.5:4b".into()),
                yes: true
            })
        );
        assert_eq!(parse(words(&["--help"])), Ok(Action::Help));
        assert_eq!(parse(words(&["-h"])), Ok(Action::Help));
        assert_eq!(parse(words(&["help"])), Ok(Action::Help));
    }

    #[test]
    fn rejects_invalid_flags_and_cloud_aliases() {
        for bad in [
            &["--unknown"][..],
            &["unknown"],
            &["status", "--bad"],
            &["models", "--bad"],
            &["pull"],
            &["pull", "--bad"],
            &["pull", "deepseek:cloud"],
            &["pull", "a", "b"],
            &["use"],
            &["use", "--hints"],
            &["use", "qwen3.5:9b", "--bad"],
            &["use", "vendor:cloud"],
            &["use", "--hints", "--hints", "qwen3.5:9b"],
            &["warm", "--bad"],
            &["warm", "model:cloud"],
            &["warm", "a", "b"],
            &["off", "extra"],
            &["off", "--bad"],
            &["setup", "--bad"],
            &["setup", "--model"],
            &["setup", "--model", "--yes"],
            &["setup", "--model", "x:cloud"],
            &["setup", "--yes", "--yes"],
            &["setup", "positional"],
        ] {
            assert!(parse(words(bad)).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn interactive_model_picker_defaults_to_recommendation_and_rejects_cloud() {
        let gib = 1024_u64 * 1024 * 1024;
        let state = LocalState {
            status: OllamaStatus::Running,
            ram_bytes: Some(16 * gib),
            free_disk_bytes: Some(40 * gib),
            installed: vec![LocalModelInfo {
                id: "custom:7b".into(),
                size_bytes: 4_000_000_000,
                loaded: false,
            }],
            can_brew: true,
            brew_installed: true,
        };
        let mut out = Vec::new();
        let choice = prompt_model_choice(&mut &b"\n"[..], &mut out, &state).unwrap();
        assert_eq!(choice.as_deref(), Some("qwen3.5:9b"));

        let mut out = Vec::new();
        let custom = prompt_model_choice(&mut &b"4\n"[..], &mut out, &state).unwrap();
        assert_eq!(custom.as_deref(), Some("custom:7b"));

        let mut out = Vec::new();
        let retry =
            prompt_model_choice(&mut &b"remote:cloud\nqwen3.5:4b\n"[..], &mut out, &state).unwrap();
        assert_eq!(retry.as_deref(), Some("qwen3.5:4b"));
        assert!(String::from_utf8(out).unwrap().contains("Cloud aliases"));

        let mut out = Vec::new();
        let cancelled = prompt_model_choice(&mut &b"q\n"[..], &mut out, &state).unwrap();
        assert_eq!(cancelled, None);
    }

    #[test]
    fn yes_no_prompt_respects_default_and_reprompts_invalid_input() {
        let mut out = Vec::new();
        assert!(prompt_yes_no(&mut &b"\n"[..], &mut out, "Proceed?", true).unwrap());
        assert!(!prompt_yes_no(&mut &b"\n"[..], &mut out, "Proceed?", false).unwrap());
        assert!(prompt_yes_no(&mut &b"maybe\nyes\n"[..], &mut out, "Proceed?", false).unwrap());
        assert!(!prompt_yes_no(&mut &b"n\n"[..], &mut out, "Proceed?", true).unwrap());
    }

    #[test]
    fn format_ram_prints_clean_gib_values() {
        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(format_ram(32 * gib), "32 GB");
        assert_eq!(format_ram(16 * gib), "16 GB");
        assert_eq!(format_ram(8 * gib), "8 GB");
    }

    #[test]
    fn setup_settings_error_preserves_older_daemon_and_permission_errors() {
        let unreachable = setup_settings_error(
            "qwen3.5:9b",
            "Vapor can't reach the daemon. Run `vapor daemon start`.".into(),
        );
        assert!(
            unreachable.contains("daemon is not running"),
            "{unreachable}"
        );
        assert!(
            unreachable.contains("vapor local use qwen3.5:9b --hints --summaries"),
            "{unreachable}"
        );

        let no_token = setup_settings_error(
            "qwen3.5:9b",
            "Could not read the daemon's local token at /tmp/tok. Start the daemon with `vapor daemon start`."
                .into(),
        );
        assert!(no_token.contains("daemon is not running"), "{no_token}");

        assert_eq!(
            setup_settings_error("qwen3.5:9b", OLD_DAEMON.into()),
            OLD_DAEMON
        );
        let person =
            "Only you can change Vapor's settings from a terminal outside an agent session.";
        assert_eq!(setup_settings_error("qwen3.5:9b", person.into()), person);
    }

    #[test]
    fn summarize_sessions_prompt_shows_claude_notice_before_prompting() {
        let mut out = Vec::new();
        assert!(!prompt_summarize_sessions(&mut &b"\n"[..], &mut out).unwrap());
        let text = String::from_utf8(out).unwrap();
        let notice_pos = text
            .find(SummaryReaders::Claude.notice())
            .expect("missing Claude summary notice");
        let prompt_pos = text
            .find("Automatic session summaries are off.")
            .expect("missing prompt");
        assert!(notice_pos < prompt_pos, "{text}");

        let mut out = Vec::new();
        assert!(prompt_summarize_sessions(&mut &b"y\n"[..], &mut out).unwrap());
    }

    fn test_of<T>(_: &T) -> &'static str {
        let closure = std::any::type_name::<T>();
        let (_, test) = closure.split_once("::").unwrap();
        test.strip_suffix("::{{closure}}").unwrap()
    }

    fn with_mock_daemon<F: Future<Output = ()>>(
        handler: impl Fn(crate::onboarding::stand_in::Asked) + Send + Sync + 'static,
        body: impl FnOnce() -> F,
    ) -> bool {
        const CHILD_ENV: &str = "VAPOR_LOCAL_MOCK_DAEMON_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(body());
            return false;
        }
        let dir = tempfile::tempdir().unwrap();
        let addr = crate::onboarding::stand_in::serve(handler);
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_of(&body), "--nocapture"])
            .env_clear()
            .env("HOME", dir.path())
            .env("VAPOR_DAEMON_URL", format!("http://{addr}"))
            .env("VAPOR_AUTH_TOKEN", "fixture")
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ended.stdout);
        let failed = String::from_utf8_lossy(&ended.stderr);
        assert!(
            ended.status.success() && said.contains("1 passed"),
            "{said}\n{failed}"
        );
        true
    }

    #[test]
    fn older_daemon_426_returns_restart_error_without_mutating_settings() {
        use std::sync::{Arc, Mutex};
        use vapor_proto::home as wire;

        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        let in_parent = with_mock_daemon(
            move |asked| {
                captured.lock().unwrap().push(asked.what.clone());
                if asked.what.starts_with("GET ") {
                    asked.answer(426, "");
                } else {
                    asked.answer(200, &serde_json::to_string(&wire::HomeReply::Done).unwrap());
                }
            },
            || async {
                let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let ollama_port = unused.local_addr().unwrap().port();
                drop(unused);

                let use_err = run_use_at(ollama_port, "qwen3.5:9b", true, true)
                    .await
                    .unwrap_err();
                assert_eq!(use_err, OLD_DAEMON);

                let off_err = run_off().await.unwrap_err();
                assert_eq!(off_err, OLD_DAEMON);

                let fetch_err = super::super::settings::fetch_settings().await.unwrap_err();
                assert_eq!(setup_settings_error("qwen3.5:9b", fetch_err), OLD_DAEMON);
            },
        );
        if in_parent {
            let requests = seen.lock().unwrap();
            let act_post = format!("POST {}", wire::ACT);
            assert_eq!(requests.len(), 3, "{requests:?}");
            assert!(
                requests.iter().all(|req| req.starts_with("GET ")),
                "expected no mutation requests on 426, saw {requests:?}"
            );
            assert!(
                !requests.contains(&act_post),
                "426 must not {act_post}, saw {requests:?}"
            );
        }
    }

    #[test]
    fn older_daemon_ignoring_local_model_returns_restart_error() {
        use vapor_proto::home::{self as wire, Home, HomeEvent, HomeReply};
        use vapor_proto::settings::Row;

        let mut home = Home::empty();
        home.settings.rows.push(Row {
            setting: Setting::QuestionHints,
            on: false,
            fixed: None,
            note: None,
        });
        home.settings.local_model = Some("other:7b".into());
        let feed = format!(
            "{}\n",
            serde_json::to_string(&HomeEvent::All(Box::new(home))).unwrap()
        );
        with_mock_daemon(
            move |asked| {
                if asked.what == format!("POST {}", wire::ACT) {
                    asked.answer(200, &serde_json::to_string(&HomeReply::Done).unwrap());
                } else {
                    asked.answer(200, &feed);
                }
            },
            || async {
                let digest = "a".repeat(64);
                let tags = json!({
                    "models": [
                        {"name": "qwen3.5:9b", "digest": digest, "size": 6_550_825_550_u64}
                    ]
                })
                .to_string();
                let ollama = crate::onboarding::stand_in::serve(move |asked| {
                    if asked.what == "GET /api/tags" {
                        asked.answer(200, &tags);
                    } else {
                        asked.answer(404, "{}");
                    }
                });

                let use_err = run_use_at(ollama.port(), "qwen3.5:9b", true, false)
                    .await
                    .unwrap_err();
                assert_eq!(use_err, OLD_DAEMON);

                let off_err = run_off().await.unwrap_err();
                assert_eq!(off_err, OLD_DAEMON);
            },
        );
    }
}
