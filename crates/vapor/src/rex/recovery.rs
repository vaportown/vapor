// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Report a fixed command to Rex. A fresh wrapper verifies its private
//! checkpoint before asking the original client to open the conversation.

mod options;
mod recorder;

pub(crate) use recorder::Recorder;

use crate::VaporClient;
use crate::approvals::ApprovalMode;
use crate::swap::RunnerConfig;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vapor_os::private_file;
use vapor_proto::{AccountRecord, ProviderKind, RESUME_FACET, TaskRecord};
use vapor_providers::rex_recovery::{
    Checkpoint, Claim, Options, Recovery, Server, View, reference,
};
use vapor_providers::trail::{profile_key, uuid};

const RULE: &str =
    r#"rex.set("resume.trust.vapor", { command = { "vapor", "rex", "restore", rex.match.uuid } })"#;

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub(crate) fn status() -> &'static str {
    match home().and_then(|p| Recovery::new(&p).settings()) {
        Some(s) if s.continue_work => "on, continue interrupted turns",
        Some(_) => "on, reopen only",
        None => "off",
    }
}

pub(crate) fn configure(mode: Option<bool>) -> Result<(), String> {
    crate::client::require_person_context("Rex recovery")?;
    let store = Recovery::new(&home().ok_or("Cannot find the local home folder.")?);
    store
        .configure(mode)
        .map_err(|e| format!("Could not save Rex recovery settings: {e}"))?;
    println!("Session recovery: {}", status());
    if mode.is_some() {
        println!("Add this rule to Rex's init.lua and run rex config reload.\n{RULE}");
        println!("Start new Vapor sessions in Rex to use recovery.");
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A different installation must not treat a missing pane as a restart.
fn server(block: &str) -> Option<Server> {
    let view = View::inspect(&super::find_rex_binary()?, block)?;
    (view.pane?.foreground == Some(std::process::id())).then_some(view.server)
}

fn profile(account: &AccountRecord) -> Option<PathBuf> {
    if account.provider == ProviderKind::Antigravity {
        let dir = home()?.join(".gemini/antigravity-cli");
        if let Some(config) = account.config_dir.as_ref()
            && Path::new(config).canonicalize().ok()? != dir.canonicalize().ok()?
        {
            return None;
        }
        Some(dir)
    } else {
        crate::swap::provider_config_dir(account, account.provider)
    }
}

fn file_matches(item: &Checkpoint, root: &Path) -> bool {
    let rel = &item.relative_file;
    let id = &item.conversation;
    if !uuid(id)
        || !private_file::open_regular_below(root, rel)
            .and_then(|f| f.metadata())
            .is_ok_and(|m| m.len() > 0)
    {
        return false;
    }
    match item.provider {
        ProviderKind::Claude => {
            rel == &Path::new("projects")
                .join(vapor_providers::claude::slug_for_cwd(&item.cwd))
                .join(format!("{id}.jsonl"))
        }
        ProviderKind::Codex => {
            rel.starts_with("sessions")
                && rel.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.starts_with("rollout-") && n.ends_with(&format!("-{id}.jsonl"))
                })
                && crate::trail::codex_subscription_rollout(&root.join(rel), id, &item.cwd)
        }
        ProviderKind::Antigravity => rel == &Path::new("conversations").join(format!("{id}.db")),
    }
}

/// Check again after leasing. A concurrent import can change the profile
/// between inspecting the pool and launching the client.
pub(crate) fn verify_account(item: &Checkpoint, account: &AccountRecord) -> Result<(), String> {
    if account.id != item.account
        || account.provider != item.provider
        || !profile(account).is_some_and(|p| {
            profile_key(&p).as_ref() == Some(&item.profile_key) && file_matches(item, &p)
        })
    {
        return Err("Vapor could not confirm the original harness and saved conversation.".into());
    }
    Ok(())
}

fn same_place(item: &Checkpoint, home: &Path, cwd: &Path, block: &str) -> bool {
    item.block == block
        && vapor_providers::host_identity::load_host_id(home).as_ref() == Some(&item.host)
        && cwd == Path::new(&item.cwd)
        && profile_key(cwd).as_ref() == Some(&item.cwd_key)
}

pub(crate) async fn prepare(id: &str) -> Result<Box<Checkpoint>, String> {
    crate::client::require_person_context("Rex recovery")?;
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        return Err("Rex can restore a session only in its own terminal.".into());
    }
    let block = super::RexEnv::detect()
        .block
        .ok_or("Rex could not identify this pane.")?;
    let home = home().ok_or("Cannot find the local home folder.")?;
    let store = Recovery::new(&home);
    let item = store
        .get(id)
        .ok_or("This recovery is off, expired, or already used.")?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    if !same_place(&item, &home, &cwd, &block) {
        return Err("This pane, host, or folder differs from the saved session.".into());
    }
    let here = server(&block).ok_or("Rex could not confirm this terminal.")?;
    if !item.admits(&block, &here) {
        return Err("This Rex server differs from the saved session.".into());
    }

    // At login Rex can start before the host service. No standalone pool
    // fallback may take a second lease while that service starts.
    let client = VaporClient::local_from_env()?;
    let ready = async {
        loop {
            if item.processes_gone()
                && let Ok(snapshot) = client.snapshot().await
            {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let pool = tokio::time::timeout(Duration::from_secs(45), ready)
        .await
        .map_err(|_| "The previous processes or the local Vapor service could not be verified.")?;
    let account = pool
        .accounts
        .iter()
        .find(|a| a.id == item.account)
        .ok_or("The original harness is unavailable.")?;
    verify_account(&item, account)?;
    Ok(Box::new(item))
}

pub(crate) async fn claim(
    client: &VaporClient,
    config: &mut RunnerConfig,
    item: &Checkpoint,
) -> Result<bool, String> {
    let block = super::RexEnv::detect()
        .block
        .ok_or("Rex could not identify this pane.")?;
    let claim = Claim {
        reference: reference(&item.session),
        session: config.session_id.clone(),
        pid: std::process::id(),
        block,
        digest: item.digest(),
    };
    let may_continue = match client.claim_rex_restore(&claim, &item.host).await? {
        Some(allowed) => allowed,
        // A CLI update can precede the daemon's idle restart. Earlier
        // daemons can adopt an ordinary session in its original pane.
        None => restore_with_earlier_host(client, &claim, item, config).await?,
    };
    Ok(may_continue && item.working && config.auto_continue)
}

async fn restore_with_earlier_host(
    client: &VaporClient,
    claim: &Claim,
    item: &Checkpoint,
    config: &mut RunnerConfig,
) -> Result<bool, String> {
    use vapor_proto::{AttachTaskRequest, TaskState};
    use vapor_providers::rex_recovery::{competing, eligible};

    // Earlier services can discard a lost terminal record at the next sweep.
    // If retained, attach before starting the client so its ordinary adoption
    // keeps the original title, timeline, and marks.
    let tasks = client.list_tasks().await?;
    let prior = tasks
        .iter()
        .find(|t| t.session_id.as_ref() == Some(&item.session));
    let owner = prior
        .map(|t| t.id.as_str())
        .or(item.earlier_terminal.as_deref())
        .ok_or("Vapor could not confirm the interrupted session.")?;
    let can_restore = match prior {
        Some(task) => eligible(task, item) && !task.resumes_native_conversation(),
        None => {
            !tasks.iter().any(|t| t.id == owner)
                && server(&claim.block).is_some_and(|here| item.after_upgrade(&claim.block, &here))
        }
    };
    if !can_restore
        || tasks.iter().any(|other| competing(other, item, owner))
        || !item.processes_gone()
    {
        return Err("Vapor could not confirm the interrupted session.".into());
    }
    let store = Recovery::new(&home().ok_or("Cannot find the local home folder.")?);
    let settings = store
        .consume(item)
        .map_err(|_| "This recovery changed or already ran.")?;
    let Some(task) = prior else {
        // An older service cannot carry a late Off decision to a fresh
        // registration. Cap this launch before it can install a review hook.
        config.approvals.mode = ApprovalMode::Off;
        config.native_auto_review = false;
        config.auto_approve_folder = false;
        config.auto_continue = false;
        config.auto_followup = false;
        return Ok(false);
    };
    client
        .attach_task(
            owner,
            &AttachTaskRequest {
                session_id: claim.session.clone(),
                pid: claim.pid,
                host_id: Some(item.host.clone()),
                account_id: item.account.clone(),
                rex_block: Some(claim.block.clone()),
                native_session_id: Some(item.conversation.clone()),
            },
        )
        .await?;
    Ok(settings.continue_work && task.state == TaskState::Working && task.attention.is_none())
}

/// The same allowlist as a checkpoint, even if Rex recovery is off. A board choice
/// is resolved only once the lease is known. The spawn report supplies that result.
pub(crate) fn for_registration(config: &RunnerConfig) -> Options {
    let mut own = config.clone();
    own.started = None;
    let login = vapor_proto::AccountId(String::new());
    if let Some(options) = options::capture(&own, own.provider, &login, None) {
        return options;
    }
    // An unknown client flag must never discard the person's limits on automatic help.
    own.extra_args.clear();
    own.model = None;
    options::capture(&own, own.provider, &login, None).expect("no client arguments")
}

/// Options belonging to one program are not arguments to another after a switch.
pub(crate) fn launched_options(
    saved: &Options,
    original: ProviderKind,
    provider: ProviderKind,
    launch: Option<&vapor_proto::dispatch::Launched>,
) -> Options {
    let mut next = saved.clone();
    if original != provider {
        next.model = None;
        next.effort = None;
        next.approval = None;
        next.sandbox = None;
        next.mode = None;
    }
    if let Some(launch) = launch {
        next.model = (!launch.model.is_empty()).then(|| launch.model.clone());
        next.effort = launch.effort.map(|level| level.name().to_owned());
        if options::arguments(provider, &next).is_none() {
            next.model = None;
            next.effort = None;
        }
    }
    next
}

/// The options that a lost session's client ran with. Vapor opens it again with them, so that
/// answers that were off stay off.
pub(crate) fn kept_options(task: &TaskRecord) -> Result<Option<Options>, String> {
    let kept = task
        .facets
        .get(RESUME_FACET)
        .and_then(|r| r.get("options"))
        .or_else(|| task.facets.get(vapor_providers::session_options::FACET));
    kept.map(|kept| serde_json::from_value(kept.clone()))
        .transpose()
        .map_err(|_| "Vapor cannot read the saved client options.".into())
}

pub(crate) fn apply(config: &mut RunnerConfig, opts: &Options) -> Result<(), String> {
    config.extra_args = options::arguments(config.provider, opts)
        .ok_or("Vapor cannot verify the saved client options.")?;
    if opts.model.is_some() {
        // The client may have changed its model since the person picked one for the launch.
        config.started = None;
    }
    config.pin_initial_provider = true;
    config.native_auto_review &= opts.native_review;
    config.auto_approve_folder &= opts.launch_questions;
    config.auto_continue &= opts.retries;
    config.auto_followup &= opts.followup;
    config.primer &= opts.primer;
    config.approvals.mode = match (
        config.approvals.mode,
        ApprovalMode::parse(&opts.permissions),
    ) {
        (ApprovalMode::Off, _) | (_, None | Some(ApprovalMode::Off)) => ApprovalMode::Off,
        (ApprovalMode::Review, _) | (_, Some(ApprovalMode::Review)) => ApprovalMode::Review,
        _ => ApprovalMode::Auto,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // [sessions.options] [approvals.off]
    #[test]
    fn registration_keeps_limits_even_with_an_option_that_cannot_be_replayed() {
        for unknown in [false, true] {
            let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
            config.approvals.mode = ApprovalMode::Off;
            config.native_auto_review = false;
            config.auto_approve_folder = false;
            config.auto_continue = false;
            config.auto_followup = false;
            config.primer = false;
            config.extra_args = vec![
                "--model".into(),
                "opus".into(),
                "--effort".into(),
                "xhigh".into(),
            ];
            if unknown {
                config
                    .extra_args
                    .extend(["--unknown".into(), "private".into()]);
            }
            let saved = for_registration(&config);
            assert!(!json!(saved).to_string().contains("private"));
            let mut next = RunnerConfig::new(ProviderKind::Claude, "/work");
            next.approvals.mode = ApprovalMode::Auto;
            next.native_auto_review = true;
            next.auto_approve_folder = true;
            next.auto_continue = true;
            next.auto_followup = true;
            next.primer = true;
            apply(&mut next, &saved).unwrap();
            assert_eq!(next.approvals.mode, ApprovalMode::Off);
            assert!(!next.native_auto_review && !next.auto_approve_folder && !next.auto_continue);
            assert!(!next.auto_followup && !next.primer);
            if !unknown {
                assert_eq!(next.extra_args, config.extra_args);
            }
        }
    }

    // [sessions.options]
    #[test]
    fn a_board_launch_supplies_the_model_and_level_for_the_next_opening() {
        use vapor_proto::home::{Client, Effort};
        let kind = ProviderKind::Claude;
        let mut config = RunnerConfig::new(kind, "/work");
        config.approvals.mode = ApprovalMode::Off;
        let flags = for_registration(&config);
        let ran = vapor_proto::dispatch::Launched {
            client: Client::Claude,
            model: "claude-opus-5-6".into(),
            effort: Some(Effort::Xhigh),
            changed: false,
        };
        let saved = launched_options(&flags, kind, kind, Some(&ran));
        let mut next = RunnerConfig::new(kind, "/work");
        apply(&mut next, &saved).unwrap();
        assert_eq!(
            next.extra_args,
            ["--model", "claude-opus-5-6", "--effort", "xhigh"]
        );
        let switched = launched_options(&saved, kind, ProviderKind::Codex, None);
        assert!(switched.model.is_none() && switched.effort.is_none());
        assert_eq!(switched.permissions, "off");
    }

    #[test]
    fn a_session_opens_again_with_the_limits_that_it_had() {
        let task: TaskRecord = serde_json::from_value(json!({
            "id": "one", "prompt": "", "title": "", "provider": "claude", "cwd": "/",
            "project": "test", "rex_session": "test", "state": "launching", "headline": "",
            "created_at_secs": 1, "updated_at_secs": 1,
            "facets": {RESUME_FACET: {"options": {
                "model": "claude-opus-9", "mode": "plan", "permissions": "off",
                "native_review": false, "launch_questions": false, "retries": false,
                "followup": false, "primer": true,
            }}},
        }))
        .unwrap();
        let mut config = RunnerConfig::new(ProviderKind::Claude, "/");
        config.started = Some((
            "/".into(),
            vapor_proto::dispatch::Started {
                family: vapor_proto::home::Family::Fable,
                effort: None,
            },
        ));
        config.approvals.mode = ApprovalMode::Auto;
        config.auto_approve_folder = true;
        config.auto_continue = true;
        apply(&mut config, &kept_options(&task).unwrap().unwrap()).unwrap();
        let args = ["--model", "claude-opus-9", "--permission-mode", "plan"];
        assert_eq!(config.extra_args, args);
        assert!(config.started.is_none(), "it names two models");
        assert_eq!(config.approvals.mode, ApprovalMode::Off);
        assert!(!config.auto_approve_folder && !config.auto_continue);
    }
}
