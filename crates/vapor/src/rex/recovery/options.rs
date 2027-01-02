// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Save the client's model and permission choices without saving an argv.

use crate::approvals::ApprovalMode;
use crate::swap::RunnerConfig;
use crate::swap::running::Kept;
use vapor_proto::AccountId;
use vapor_proto::ProviderKind::{self, Antigravity, Claude, Codex, Grok};
use vapor_providers::model_cache;
use vapor_providers::rex_recovery::Options;
use vapor_providers::trail::{model_id, uuid};

/// A checkpoint can restore a session without the person. Save it only when
/// every launch choice can be restored.
pub(super) fn capture(
    config: &RunnerConfig,
    kind: ProviderKind,
    login: &AccountId,
    used: Option<&Kept>,
) -> Option<Options> {
    let (options, all) = known(config, kind, login, used);
    all.then_some(options)
}

/// Start with the explicit limit. A temporary file setting can change before
/// reopen. Apply any tighter client restrictions after this step. [settings.now]
fn saved_permissions(config: &RunnerConfig) -> String {
    let Some((reader, _)) = &config.settings else {
        return config.approvals.mode.as_str().into();
    };
    let mode = match (reader.limit, reader.permissions.fixed) {
        (ApprovalMode::Auto, Some(ApprovalMode::Auto)) => "fixed-auto",
        (ApprovalMode::Review, Some(ApprovalMode::Review)) => "fixed-review",
        (limit, _) => limit.as_str(),
    };
    if reader.permissions.no_copy {
        format!("no-copy:{mode}")
    } else {
        mode.to_owned()
    }
}

/// The options that a session can be opened with again, and whether these are all of them.
pub(super) fn known(
    config: &RunnerConfig,
    kind: ProviderKind,
    login: &AccountId,
    used: Option<&Kept>,
) -> (Options, bool) {
    let mut opts = Options {
        model: None,
        effort: None,
        sandbox: None,
        approval: None,
        mode: None,
        permissions: saved_permissions(config),
        native_review: config.native_auto_review,
        launch_questions: config.auto_approve_folder,
        retries: config.auto_continue,
        followup: config.auto_followup,
        primer: config.primer,
    };
    let mut all = true;
    if kind == config.provider {
        opts.model.clone_from(&config.model);
        // The picked model is no argument of the session's, so name it first: the person's
        // own arguments come after it and win.
        let picked = config
            .started
            .as_ref()
            .and_then(|(home, started)| {
                let offer = model_cache::offer(home, login, started.family)?;
                Some(offer.args(started))
            })
            .unwrap_or_default();
        let mut args = picked
            .iter()
            .chain(&config.extra_args)
            .map(String::as_str)
            .take_while(|arg| *arg != "--");
        while let Some(arg) = args.next() {
            all &= take(&mut opts, kind, arg, &mut args).is_some();
        }
    }
    note(&mut opts, used);
    all &= leave_out_unknown(kind, &mut opts).is_empty();
    if kind == Grok {
        let args = if config.provider == Grok {
            config.extra_args.as_slice()
        } else {
            &[]
        };
        all &= grok_recovery(
            &mut opts,
            used.is_some_and(|launch| launch.login_bound),
            args,
        );
    }
    (opts, all)
}

/// Apply the same limits to a Rex checkpoint and a task opened from Home.
/// Keep tool lists, sandbox profiles, and the environment out of both.
/// A false result also rules out unattended recovery. [sessions.open]
pub(super) fn grok_recovery(opts: &mut Options, login_bound: bool, args: &[String]) -> bool {
    if !login_bound && vapor_providers::grok::can_switch_clients(args) {
        return true;
    }
    only_read(Grok, opts);
    opts.turn_off_approvals();
    false
}

/// Takes out every word that no start of this client may name, and answers with the names of
/// those options. One of them is no reason to forget the others.
pub(super) fn leave_out_unknown(kind: ProviderKind, opts: &mut Options) -> Vec<&'static str> {
    type Field = fn(&mut Options) -> &mut Option<String>;
    let fields: [(&str, Field); 5] = [
        ("model", |opts| &mut opts.model),
        ("effort", |opts| &mut opts.effort),
        ("sandbox", |opts| &mut opts.sandbox),
        ("approval", |opts| &mut opts.approval),
        ("mode", |opts| &mut opts.mode),
    ];
    let unknown = fields.into_iter().filter(|(_, field)| {
        let mut one = Options::default();
        field(&mut one).clone_from(field(opts));
        let unknown = arguments(kind, &one).is_none();
        if unknown {
            *field(opts) = None;
        }
        unknown
    });
    let mut unknown: Vec<_> = unknown.map(|(name, _)| name).collect();
    // Grok can accept either setting alone but reject the pair. Preserve
    // the model and every restriction when a checkpoint mixes releases.
    if kind == Grok
        && !vapor_providers::grok::accepts(opts.model.as_deref(), opts.effort.as_deref())
    {
        opts.effort = None;
        unknown.push("effort");
    }
    unknown
}

/// The strictest start of this client: it only reads, and the person answers its questions.
pub(super) fn only_read(kind: ProviderKind, opts: &mut Options) {
    if kind == Codex {
        opts.sandbox = Some("read-only".into());
        opts.approval = Some("on-request".into());
    } else {
        opts.mode = Some("plan".into());
    }
    opts.permissions = if opts.permissions.starts_with("no-copy:") {
        "no-copy:off".into()
    } else {
        "off".into()
    };
    opts.native_review = false;
}

/// Takes one option with its value. An unknown one can change the workspace or the permission
/// policy, so it answers nothing for it.
fn take<'a>(
    opts: &mut Options,
    kind: ProviderKind,
    arg: &'a str,
    args: &mut impl Iterator<Item = &'a str>,
) -> Option<()> {
    let (key, value) = arg
        .split_once('=')
        .map_or((arg, None), |(key, value)| (key, Some(value)));
    let mut value = || value.or_else(|| args.next());
    match (kind, key) {
        (_, "--model") | (Codex | Grok, "-m") => opts.model = Some(value()?.into()),
        (Claude | Antigravity | Grok, "--effort") | (Grok, "--reasoning-effort") => {
            opts.effort = Some(value()?.into())
        }
        (Codex, "-c" | "--config") => {
            let (setting, val) = value()?.split_once('=')?;
            if setting != "model_reasoning_effort" {
                return None;
            }
            opts.effort = Some(val.trim_matches('"').to_owned());
        }
        (Codex, "-s" | "--sandbox") => opts.sandbox = Some(value()?.into()),
        (Codex, "-a" | "--ask-for-approval") => opts.approval = Some(value()?.into()),
        (Claude | Grok, "--permission-mode") | (Antigravity, "--mode") => {
            opts.mode = Some(value()?.into())
        }
        (Claude | Grok, "--resume" | "--session-id" | "-r")
        | (Grok, "-s")
        | (Antigravity, "--conversation" | "--resume" | "-r")
        | (Codex, "resume") => {
            if !uuid(value()?) {
                return None;
            }
        }
        (Antigravity, "--prompt-interactive" | "-i") => {
            value()?;
        }
        (_, word) if !word.starts_with('-') => {}
        _ => return None,
    }
    Some(())
}

/// What the launch really used outranks what the session's own options say.
fn note(opts: &mut Options, used: Option<&Kept>) {
    let Some(used) = used else {
        return;
    };
    if let Some(model) = used.model() {
        opts.model = Some(model.to_owned());
    }
    // Ultracode is no level. The client's own record brings it back.
    // After `/effort auto` a restore names no level either.
    if used.effort() == Some("auto") {
        opts.effort = None;
    }
    if let Some(effort) = used
        .effort()
        .filter(|e| vapor_providers::mission_routing::supported_effort(e))
    {
        opts.effort = Some(effort.to_owned());
    }
}

pub(super) fn arguments(kind: ProviderKind, opts: &Options) -> Option<Vec<String>> {
    if kind == Grok
        && !vapor_providers::grok::accepts(opts.model.as_deref(), opts.effort.as_deref())
    {
        return None;
    }
    let mut args = Vec::new();
    if let Some(model) = &opts.model {
        if !model_id(model)
            && !(kind == Antigravity && model.len() <= 160 && model.split(' ').all(model_id))
        {
            return None;
        }
        args.extend(["--model".into(), model.clone()]);
    }
    if let Some(effort) = &opts.effort {
        if effort != "none" && !vapor_providers::mission_routing::supported_effort(effort) {
            return None;
        }
        if kind == Codex {
            args.extend(["-c".into(), format!("model_reasoning_effort={effort}")]);
        } else {
            args.extend(["--effort".into(), effort.clone()]);
        }
    }
    if let Some(sandbox) = &opts.sandbox {
        if kind != Codex || !matches!(sandbox.as_str(), "read-only" | "workspace-write") {
            return None;
        }
        args.extend(["--sandbox".into(), sandbox.clone()]);
    }
    if let Some(approval) = &opts.approval {
        if kind != Codex
            || !matches!(
                approval.as_str(),
                "untrusted" | "on-request" | "on-failure" | "never"
            )
        {
            return None;
        }
        args.extend(["--ask-for-approval".into(), approval.clone()]);
    }
    if let Some(mode) = &opts.mode {
        let name = match (kind, mode.as_str()) {
            (Claude, "manual")
            | (Claude | Grok, "default" | "plan" | "acceptEdits" | "auto" | "dontAsk") => {
                "--permission-mode"
            }
            (Antigravity, "plan" | "accept-edits" | "auto") => "--mode",
            _ => return None,
        };
        args.extend([name.into(), mode.clone()]);
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(kind: ProviderKind, args: &[&str]) -> Option<Options> {
        let mut config = RunnerConfig::new(kind, "/work");
        config.initial_prompt = Some("private turn".into());
        config.extra_args = args.iter().map(|s| s.to_string()).collect();
        let (options, all) = known(&config, kind, &AccountId("a".into()), None);
        all.then_some(options)
    }

    // [sessions.open] Invalid settings must not clear an unrelated restriction.
    #[test]
    fn grok_requires_a_person_to_reopen_a_login_bound_to_its_profile() {
        let config = RunnerConfig::new(Grok, "/work");
        let mut launch = Kept::default();
        assert!(!launch.login_bound);
        launch.login_bound = true;
        let id = AccountId("grok:one".into());
        let (options, all) = known(&config, Grok, &id, Some(&launch));
        assert!(!all);
        assert_eq!(options.mode.as_deref(), Some("plan"));
        assert_eq!(options.permissions, "off");
        assert!(!options.retries && !options.launch_questions && !options.followup);
    }

    #[test]
    fn grok_recovery_keeps_plan_mode_when_the_effort_belongs_to_another_release() {
        for (model, effort) in [("grok-4.7", "max"), ("grok-5-beta", "xhigh")] {
            let mut options =
                saved(Grok, &["--model", model, "--permission-mode", "plan"]).unwrap();
            options.effort = Some(effort.into());
            options.permissions = "off".into();
            let mut config = RunnerConfig::new(Grok, "/work");
            super::super::apply(&mut config, &options);
            assert_eq!(
                config.extra_args,
                ["--model", model, "--permission-mode", "plan"]
            );
            assert_eq!(config.left_out, ["effort"]);
        }
    }

    #[test]
    fn grok_recovers_the_model_effort_and_mode_without_a_prompt_or_session_id() {
        let grok = ProviderKind::Grok;
        let options = saved(
            grok,
            &[
                "-m",
                "grok-5-beta",
                "--reasoning-effort=high",
                "--permission-mode",
                "plan",
                "-s",
                "0b0f4d3e-6b1f-4d7c-9a55-0d6f0f1c2a3b",
                "--",
                "private prompt",
            ],
        )
        .unwrap();
        assert_eq!(
            arguments(grok, &options).unwrap(),
            [
                "--model",
                "grok-5-beta",
                "--effort",
                "high",
                "--permission-mode",
                "plan"
            ]
        );
        let four = saved(grok, &["--model=grok-4.7", "--effort=xhigh"]).unwrap();
        assert_eq!(
            arguments(grok, &four).unwrap(),
            ["--model", "grok-4.7", "--effort", "xhigh"]
        );
        for wrong in [
            "--model=other",
            "--effort=ultra",
            "--permission-mode=bypassPermissions",
            "--resume=last",
        ] {
            assert!(saved(grok, &[wrong]).is_none());
        }
    }

    // [sessions.open] Never replay an unsupported Grok restriction as an
    // unrestricted session, even when the person reopens it from Home.
    #[test]
    fn grok_registration_falls_back_to_plan_when_restrictions_cannot_be_saved() {
        for restriction in ["--deny=Shell", "--sandbox=enabled", "--no-subagents"] {
            let mut config = RunnerConfig::new(Grok, "/work");
            config.extra_args = vec!["--effort=high".into(), restriction.into()];
            config.auto_continue = true;
            config.auto_followup = true;
            assert!(saved(Grok, &[restriction]).is_none());
            let options = super::super::for_registration(&config);
            assert_eq!(options.mode.as_deref(), Some("plan"), "{restriction}");
            assert_eq!(options.effort.as_deref(), Some("high"));
            assert_eq!(options.permissions, "off");
            assert!(!options.retries && !options.followup && !options.native_review);
            assert!(!options.launch_questions);
        }
    }

    #[test]
    fn a_picked_model_is_restored() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join(".cache/vapor");
        std::fs::create_dir_all(&cache).unwrap();
        let lists = serde_json::json!({"a": {
            "folder": "", "program": "", "asked": 1, "read": 1,
            "offers": [{"login": "a", "family": "opus", "release": "claude-opus-9",
                        "efforts": ["high"]}],
        }});
        std::fs::write(cache.join("models.json"), lists.to_string()).unwrap();
        let mut config = RunnerConfig::new(Claude, "/work");
        config.started = Some((
            home.path().to_owned(),
            vapor_proto::dispatch::Started::new(
                vapor_proto::home::Family::Opus,
                Some(vapor_proto::home::Effort::High),
            ),
        ));
        let (options, _) = known(&config, Claude, &AccountId("a".into()), None);
        assert_eq!(
            arguments(Claude, &options).unwrap(),
            ["--model", "claude-opus-9", "--effort", "high"]
        );
    }

    #[test]
    fn restore_preserves_policy_and_effort_without_replaying_a_prompt() {
        let options = saved(
            Codex,
            &[
                "-m",
                "model-v1",
                "-c",
                r#"model_reasoning_effort="persistent""#,
                "private turn",
                "--sandbox=read-only",
                "--ask-for-approval",
                "on-request",
                "--",
                "--model",
                "private turn",
            ],
        )
        .unwrap();
        assert!(
            !serde_json::to_string(&options)
                .unwrap()
                .contains("private turn")
        );
        assert_eq!(
            arguments(Codex, &options).unwrap(),
            [
                "--model",
                "model-v1",
                "-c",
                "model_reasoning_effort=persistent",
                "--sandbox",
                "read-only",
                "--ask-for-approval",
                "on-request",
            ]
        );
        let agy = saved(
            Antigravity,
            &[
                "--conversation",
                "12345678-aaaa-4bbb-8ccc-0123456789ab",
                "--mode=plan",
                "--model",
                "Example 4 Medium",
                "--prompt-interactive=private turn",
            ],
        )
        .unwrap();
        assert_eq!(
            arguments(Antigravity, &agy).unwrap(),
            ["--model", "Example 4 Medium", "--mode", "plan"]
        );
        let claude = saved(
            Claude,
            &[
                "--permission-mode",
                "manual",
                "--resume",
                "12345678-aaaa-4bbb-8ccc-0123456789ab",
            ],
        )
        .unwrap();
        assert_eq!(
            arguments(Claude, &claude).unwrap(),
            ["--permission-mode", "manual"]
        );
    }

    #[test]
    fn rex_saves_routed_ultra_and_claude_default_permissions() {
        let opts = saved(Codex, &["-c", "model_reasoning_effort=ultra"]).unwrap();
        assert_eq!(
            arguments(Codex, &opts).unwrap(),
            ["-c", "model_reasoning_effort=ultra"]
        );
        let opts = saved(Claude, &["--permission-mode", "default"]).unwrap();
        assert_eq!(
            arguments(Claude, &opts).unwrap(),
            ["--permission-mode", "default"]
        );
    }

    #[test]
    fn unsupported_and_ambiguous_options_fail_closed_on_save_and_restore() {
        for args in [
            &["--model", "--unexpected"][..],
            &["-c", "some.other.setting=value"],
            &["-c", "model_reasoning_effort=high\nother=1"],
            &["--profile", "other"],
            &["--sandbox", "danger-full-access"],
            &["resume", "--last"],
            &["--ask-for-approval"],
        ] {
            assert!(saved(Codex, args).is_none(), "{args:?}");
        }
        // Without Rex the session still opens again with what is known.
        let mut config = RunnerConfig::new(Claude, "/work");
        for (args, kept) in [
            (
                "--verbose --permission-mode plan --settings mine.json --model opus",
                "--model opus --permission-mode plan",
            ),
            (
                "--permission-mode dontAsk --effort enormous",
                "--permission-mode dontAsk",
            ),
            (
                "--dangerously-skip-permissions --effort max",
                "--effort max",
            ),
        ] {
            config.extra_args = args.split(' ').map(str::to_owned).collect();
            let options = super::super::for_registration(&config);
            assert_eq!(
                arguments(Claude, &options).unwrap().join(" "),
                kept,
                "{args}"
            );
        }
        let mut options = saved(Claude, &[]).unwrap();
        options.model = Some("--settings".into());
        assert!(arguments(Claude, &options).is_none());
        options.model = None;
        options.mode = Some("bypassPermissions".into());
        assert!(arguments(Claude, &options).is_none());
        options.mode = Some("plan".into());
        assert!(arguments(Codex, &options).is_none());
    }
}
