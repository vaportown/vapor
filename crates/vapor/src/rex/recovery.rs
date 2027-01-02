// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Report a fixed command to Rex. A fresh wrapper verifies its private
//! checkpoint before asking the original client to open the conversation.

mod options;
mod recorder;

pub(crate) use recorder::Recorder;

use crate::VaporClient;
use crate::approvals::ApprovalMode;
use crate::swap::settings::Permissions;
use crate::swap::{RunnerConfig, Runs};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use vapor_os::private_file;
use vapor_proto::{AccountRecord, ProviderKind, RESUME_FACET, TaskRecord};
use vapor_providers::rex_recovery::{
    Checkpoint, Claim, Options, Recovery, Server, View, reference,
};
use vapor_providers::session_options::Saved;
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
    if account.has_agy_profile() {
        vapor_providers::agy_profile::local_config(&home()?, account).ok()
    } else if account.provider == ProviderKind::Antigravity {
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
        // `/cd` and a worktree move it to the project of another folder.
        ProviderKind::Claude => {
            rel.starts_with("projects")
                && rel.components().count() == 3
                && rel.ends_with(format!("{id}.jsonl"))
        }
        ProviderKind::Codex => {
            rel.starts_with("sessions")
                && vapor_providers::codex::conversation_of(rel) == Some(id)
                && crate::trail::codex_subscription_rollout(&root.join(rel), id)
        }
        ProviderKind::Grok => vapor_providers::grok::transcript(root, &item.cwd, id)
            .is_some_and(|path| path == root.join(rel)),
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
    Ok(may_continue && config.auto_continue)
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
    let working = task.state == TaskState::Working && task.attention.is_none();
    Ok(settings.continue_work && item.working && working)
}

/// The same allowlist as a checkpoint, even if Rex recovery is off. A board choice
/// is resolved only once the lease is known. The spawn report supplies that result.
/// An option that Vapor doesn't know never discards the mode, the model, or the person's
/// limits on automatic help.
pub(crate) fn for_registration(config: &RunnerConfig) -> Options {
    let mut own = config.clone();
    own.started = None;
    let login = vapor_proto::AccountId(String::new());
    options::known(&own, own.provider, &login, None).0
}

/// Options belonging to one program are not arguments to another after a switch.
pub(crate) fn launched_options(
    saved: &Options,
    original: ProviderKind,
    provider: ProviderKind,
    runs: &Runs,
) -> Options {
    let mut next = saved.clone();
    if original != provider {
        next.model = None;
        next.effort = None;
        next.approval = None;
        next.sandbox = None;
        next.mode = None;
    }
    if let Some(launch) = &runs.launch {
        next.model = (!launch.model.is_empty()).then(|| launch.model.clone());
        next.effort = launch.effort.map(|level| level.name().to_owned());
        if options::arguments(provider, &next).is_none() {
            next.model = None;
            next.effort = None;
        }
    }
    if provider == ProviderKind::Grok {
        // The original flags were checked before the launch. The login
        // is known only after selection, including a switch into Grok.
        options::grok_recovery(&mut next, runs.login_bound, &[]);
    }
    next
}

/// The options that a lost session's client ran with. Vapor opens it again with them, so that
/// answers that were off stay off.
pub(crate) fn kept_options(task: &TaskRecord) -> Option<Saved> {
    let kept = task
        .facets
        .get(RESUME_FACET)
        .and_then(|r| r.get("options"))
        .or_else(|| task.facets.get(vapor_providers::session_options::FACET));
    kept.cloned().map(Saved::from)
}

/// Goes on with the saved options, whichever release saved them. No session ends over one that
/// this release can't use: it is left out, and [`RunnerConfig::left_out`] names it.
pub(crate) fn apply(config: &mut RunnerConfig, saved: &Options) -> Permissions {
    let mut opts = saved.clone();
    let unknown = options::leave_out_unknown(config.provider, &mut opts);
    config.left_out.extend(unknown.into_iter().map(Into::into));
    // Nobody can tell how much a lost limit allowed, or whether an option that only another
    // release knows is one. Without these the client does no more than before.
    let no_limits = [
        "model",
        "effort",
        "permissions",
        "native_review",
        "launch_questions",
        "retries",
        "followup",
        "primer",
    ];
    if !config
        .left_out
        .iter()
        .all(|name| no_limits.contains(&&**name))
    {
        options::only_read(config.provider, &mut opts);
    }
    let args = options::arguments(config.provider, &opts).unwrap_or_default();
    config.use_saved_args(args);
    config.pin_initial_provider = true;
    config.native_auto_review &= opts.native_review;
    config.auto_approve_folder &= opts.launch_questions;
    config.auto_continue &= opts.retries;
    config.auto_followup &= opts.followup;
    config.primer &= opts.primer;
    // Keep the existing string field. Older wrappers treat unfamiliar
    // choices as Off. A plain "auto" was never proof of an explicit flag.
    let no_copy = opts.permissions.strip_prefix("no-copy:");
    let (limit, fixed) = match no_copy.unwrap_or(&opts.permissions) {
        "fixed-auto" => (ApprovalMode::Auto, Some(ApprovalMode::Auto)),
        "fixed-review" => (ApprovalMode::Review, Some(ApprovalMode::Review)),
        value => {
            let limit = ApprovalMode::parse(value);
            if limit.is_none() {
                config.left_out.push("permissions".into());
            }
            (limit.unwrap_or(ApprovalMode::Off), None)
        }
    };
    config.approvals.mode = Permissions::restrict(config.approvals.mode, limit);
    config.left_out.sort();
    config.left_out.dedup();
    Permissions {
        fixed,
        no_copy: no_copy.is_some(),
    }
}

/// What the person should know about saved options that this release can't use.
pub(crate) fn left_out_notice(config: &RunnerConfig) -> Option<String> {
    let names = config.left_out.join(", ");
    let names = names.escape_debug();
    (!config.left_out.is_empty())
        .then(|| format!("This version can't use these saved options of the session: {names}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // [sessions.options] [settings.now]
    #[test]
    fn a_move_and_repeated_reopens_keep_launch_choices_and_reread_files() {
        use crate::approvals::ApprovalSettings;
        use crate::swap::settings::Reader;
        use ProviderKind::{Claude, Codex};
        use vapor_proto::settings::Saved;

        let home = tempfile::tempdir().unwrap();
        let path = ApprovalSettings::path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let saved = home.path().join(Saved::FILE);
        let login = vapor_proto::AccountId("fixture".into());
        for fixed in [
            None,
            Some(ApprovalMode::Off),
            Some(ApprovalMode::Review),
            Some(ApprovalMode::Auto),
        ] {
            let mut config = RunnerConfig::new(Claude, "/work");
            config.native_auto_review = true;
            let mut permissions = Permissions {
                fixed,
                no_copy: false,
            };
            for opening in 0..3 {
                let auto = opening == 1;
                let mode = if auto {
                    ApprovalMode::Auto
                } else {
                    ApprovalMode::Off
                };
                std::fs::write(&path, json!({"mode": mode.as_str()}).to_string()).unwrap();
                std::fs::write(
                    &saved,
                    json!({"confirmed": 1, "continue-turns": auto}).to_string(),
                )
                .unwrap();
                let reader = Reader::start(
                    &config,
                    permissions,
                    false,
                    Some(home.path().to_owned()),
                    |name| {
                        (opening == 0 && name == "VAPOR_AUTO_SWITCH_SLOT").then(|| "0".to_owned())
                    },
                )
                .unwrap();
                let initial = reader.request().blocking_recv().unwrap().0;
                let expected = fixed.unwrap_or(mode);
                assert_eq!(initial.approvals.mode, expected);
                assert_eq!(initial.approve_folder, expected == ApprovalMode::Auto);
                assert!(!initial.copy_conversation);
                assert_eq!(initial.continue_turns, auto);
                assert_eq!(
                    initial.followup_turns,
                    auto && expected == ApprovalMode::Auto
                );
                config.use_settings(reader, initial);
                assert_eq!(
                    config.native_auto_review,
                    fixed.is_none_or(|mode| mode == ApprovalMode::Auto)
                );

                let moved = launched_options(
                    &for_registration(&config),
                    config.provider,
                    Codex,
                    &Runs::default(),
                );
                let checkpoint = options::capture(&config, Codex, &login, None).unwrap();
                assert_eq!(moved, checkpoint);
                let mut next = RunnerConfig::new(Codex, "/work");
                next.native_auto_review = true;
                permissions = apply(&mut next, &checkpoint);
                config = next;
            }
        }
    }

    // [sessions.open] A settings reader saves an explicit choice, but cannot
    // re-enable automatic actions when a Grok restriction cannot be restored.
    #[test]
    fn grok_reopens_a_restricted_session_with_approvals_off_even_under_fixed_auto() {
        use crate::swap::settings::Reader;
        use ApprovalMode::{Auto, Off};
        use ProviderKind::Grok;

        for no_copy in [false, true] {
            let mut config = RunnerConfig::new(Grok, "/work");
            config.approvals.mode = Auto;
            config.extra_args = vec!["--sandbox=read-only".into(), "--effort=high".into()];
            let permissions = Permissions {
                fixed: Some(Auto),
                no_copy,
            };
            let reader = Reader::start(&config, permissions, false, None, |_| None).unwrap();
            let initial = reader.request().blocking_recv().unwrap().0;
            config.use_settings(reader, initial);
            let login = vapor_proto::AccountId("grok:example".into());
            assert!(options::capture(&config, Grok, &login, None).is_none());

            let saved = for_registration(&config);
            assert_eq!(saved.mode.as_deref(), Some("plan"));
            assert_eq!(saved.effort.as_deref(), Some("high"));
            assert_eq!(
                saved.permissions,
                if no_copy { "no-copy:off" } else { "off" }
            );
            let mut reopened = RunnerConfig::new(Grok, "/work");
            reopened.approvals.mode = Auto;
            let restored = apply(&mut reopened, &saved);
            assert_eq!(restored.no_copy, no_copy);
            assert_eq!(restored.fixed, None);
            assert_eq!(reopened.approvals.mode, Off);
            assert!(!reopened.auto_continue && !reopened.auto_followup);
            assert!(!reopened.native_auto_review && !reopened.auto_approve_folder);

            config.extra_args.clear();
            let saved = options::capture(&config, Grok, &login, None).unwrap();
            assert_eq!(
                saved.permissions,
                if no_copy {
                    "no-copy:fixed-auto"
                } else {
                    "fixed-auto"
                }
            );
        }
    }

    #[test]
    fn an_environment_choice_survives_without_the_original_environment() {
        use crate::swap::settings::Reader;

        let mut config = RunnerConfig::new(ProviderKind::Claude, "/work");
        config.auto_continue = false;
        config.auto_followup = false;
        let reader = Reader::start(&config, Permissions::default(), false, None, |name| {
            (name == "VAPOR_APPROVALS").then(|| "review".to_owned())
        })
        .unwrap();
        let initial = reader.request().blocking_recv().unwrap().0;
        config.use_settings(reader, initial);
        let saved = for_registration(&config);
        let mut next = RunnerConfig::new(config.provider, "/work");
        let permissions = apply(&mut next, &saved);
        let reader = Reader::start(&next, permissions, false, None, |_| None).unwrap();
        let restored = reader.request().blocking_recv().unwrap().0;
        assert_eq!(restored.approvals.mode, ApprovalMode::Review);
        assert!(!restored.approve_folder && !restored.continue_turns && !restored.followup_turns);
        assert!(restored.copy_conversation);
    }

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
            apply(&mut next, &saved);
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
        let runs = Runs {
            launch: Some(ran),
            ..Runs::default()
        };
        let saved = launched_options(&flags, kind, kind, &runs);
        let mut next = RunnerConfig::new(kind, "/work");
        apply(&mut next, &saved);
        assert_eq!(
            next.extra_args,
            ["--model", "claude-opus-5-6", "--effort", "xhigh"]
        );
        let switched = launched_options(&saved, kind, ProviderKind::Codex, &Runs::default());
        assert!(switched.model.is_none() && switched.effort.is_none());
        assert_eq!(switched.permissions, "off");
    }

    /// The start of a session with the options that another release saved.
    fn goes_on(kind: ProviderKind, saved: &serde_json::Value) -> (RunnerConfig, Permissions) {
        let saved = Saved::from(saved.clone());
        let mut config = RunnerConfig::new(kind, "/work");
        config.approvals.mode = ApprovalMode::Auto;
        config.native_auto_review = true;
        config.left_out = saved.left_out;
        let permissions = apply(&mut config, &saved.options);
        (config, permissions)
    }

    fn all_on(permissions: &str) -> serde_json::Value {
        json!({
            "model": null, "effort": null, "sandbox": null, "approval": null, "mode": null,
            "permissions": permissions, "native_review": true, "launch_questions": true,
            "retries": true, "followup": true, "primer": true,
        })
    }

    /// These lists never change. A session that version 0.8.0 started can move into this
    /// release with any of them, or be opened again.
    #[test]
    fn every_option_that_0_8_0_can_save_counts() {
        use ProviderKind::{Antigravity, Claude, Codex};
        const LEVELS: &str = "none minimal low medium high xhigh persistent max ultra";
        for (kind, name, values) in [
            (Claude, "model", "opus claude-opus-5-6"),
            (Claude, "effort", LEVELS),
            (
                Claude,
                "mode",
                "default plan manual acceptEdits auto dontAsk",
            ),
            (Codex, "model", "gpt-6.3-astra"),
            (Codex, "effort", LEVELS),
            (Codex, "sandbox", "read-only workspace-write"),
            (Codex, "approval", "untrusted on-request on-failure never"),
            (Antigravity, "model", "gemini-4-neon-xhigh"),
            (Antigravity, "effort", LEVELS),
            (Antigravity, "mode", "plan accept-edits auto"),
        ] {
            for value in values.split(' ') {
                let mut saved = all_on("auto");
                saved[name] = json!(value);
                let (config, _) = goes_on(kind, &saved);
                assert!(config.left_out.is_empty(), "{name} {value}");
                assert_eq!(config.approvals.mode, ApprovalMode::Auto);
                let last = config.extra_args.last().unwrap();
                assert!(last.ends_with(value), "{name} {value}: {last}");
            }
        }
        use ApprovalMode::{Auto, Off, Review};
        for (mode, limit, fixed) in [
            ("auto", Auto, None),
            ("review", Review, None),
            ("off", Off, None),
            ("fixed-auto", Auto, Some(Auto)),
            ("fixed-review", Review, Some(Review)),
        ] {
            for copies in ["", "no-copy:"] {
                let saved = all_on(&format!("{copies}{mode}"));
                let (config, permissions) = goes_on(Claude, &saved);
                assert_eq!((config.approvals.mode, permissions.fixed), (limit, fixed));
                assert_eq!(permissions.no_copy, !copies.is_empty());
                assert!(config.left_out.is_empty() && config.native_auto_review);
            }
        }
    }

    #[test]
    fn an_option_that_this_release_does_not_know_never_ends_a_session() {
        use ProviderKind::{Claude, Codex};
        let mut saved = all_on("no-copy:auto");
        assert_eq!(left_out_notice(&goes_on(Claude, &saved).0), None);
        saved["model"] = json!("opus");
        saved["mode"] = json!("acceptEdits");
        saved["effort"] = json!("tremendous");
        saved["retries"] = json!("often");
        let (config, permissions) = goes_on(Claude, &saved);
        assert_eq!(config.left_out, ["effort", "retries"]);
        let args = ["--model", "opus", "--permission-mode", "acceptEdits"];
        assert_eq!(config.extra_args, args);
        assert_eq!(config.approvals.mode, ApprovalMode::Auto);
        assert!(config.native_auto_review && !config.auto_continue && permissions.no_copy);

        // Nobody can tell how much a lost limit allowed, so the client gets its strictest. An
        // option that only another release knows can be a limit too.
        for (name, lost) in [
            ("mode", json!("everything")),
            ("mode", json!(7)),
            ("may\u{1b}write", json!(false)),
        ] {
            let mut saved = saved.clone();
            saved[name] = lost;
            let (config, permissions) = goes_on(Claude, &saved);
            assert_eq!(config.left_out, ["effort", name, "retries"]);
            let args = ["--model", "opus", "--permission-mode", "plan"];
            assert_eq!(config.extra_args, args);
            assert_eq!(config.approvals.mode, ApprovalMode::Off);
            assert!(!config.native_auto_review && permissions.no_copy);
            let notice = left_out_notice(&config).unwrap();
            assert!(!notice.contains(char::is_control), "{notice}");
        }
        let mut saved = all_on("superb");
        let (config, _) = goes_on(Codex, &saved);
        assert_eq!(config.left_out, ["permissions"]);
        assert_eq!(config.approvals.mode, ApprovalMode::Off);
        saved["sandbox"] = json!("wide-open");
        let (config, _) = goes_on(Codex, &saved);
        assert_eq!(config.left_out, ["sandbox"]);
        let args = ["--sandbox", "read-only", "--ask-for-approval", "on-request"];
        assert_eq!(config.extra_args, args);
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
            vapor_proto::dispatch::Started::new(vapor_proto::home::Family::Fable, None),
        ));
        config.approvals.mode = ApprovalMode::Auto;
        config.auto_approve_folder = true;
        config.auto_continue = true;
        apply(&mut config, &kept_options(&task).unwrap().options);
        let args = ["--model", "claude-opus-9", "--permission-mode", "plan"];
        assert_eq!(config.extra_args, args);
        assert_eq!(
            config.started.unwrap().1.family,
            vapor_proto::home::Family::Fable
        );
        assert_eq!(config.approvals.mode, ApprovalMode::Off);
        assert!(!config.auto_approve_folder && !config.auto_continue);
    }
}
