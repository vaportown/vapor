// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Accepted arguments for a Grok subscription and the subset that may
//! follow a session to another login or client.

use super::{GrokRelease, accepts};
use crate::trail;

/// The native commands and aliases must never become the first prompt.
pub const COMMANDS: &[&str] = &[
    "about",
    "agent",
    "agent-host",
    "ah",
    "automations",
    "bedrock",
    "clone",
    "cloud",
    "completions",
    "dashboard",
    "doctor",
    "du",
    "disk-usage",
    "env",
    "export",
    "generate-rule",
    "rule",
    "help",
    "inspect",
    "leader",
    "login",
    "logout",
    "mcp",
    "memory",
    "models",
    "persist",
    "plugin",
    "sessions",
    "setup",
    "team",
    "trace",
    "update",
    "usage",
    "version",
    "v",
    "whoami",
    "worker",
    "worktree",
    "wrap",
];

/// No shorthand such as "auto", a model from an endpoint, or a resume
/// by title. These would let the launch spend a different subscription.
struct Options<'a> {
    flags: Vec<String>,
    portable: bool,
    session: Option<(&'static str, String)>,
    prompt: &'a [String],
    single: Option<&'a str>,
    output: Option<&'a str>,
    pin: Option<GrokRelease>,
    level: Option<&'a str>,
}

fn options<'a>(model: Option<&str>, extra: &'a [String]) -> Result<Options<'a>, String> {
    let mut options = extra
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .enumerate();
    let mut prompt = extra
        .iter()
        .position(|a| a == "--")
        .map_or(&[][..], |at| &extra[at + 1..]);
    let mut release = model;
    let mut level = None;
    let mut session = None;
    let mut single = None;
    let mut output = None;
    let mut argv = Vec::new();
    let mut portable = true;
    while let Some((at, arg)) = options.next() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(a, b)| (a, Some(b)));
        let mut next = || {
            value
                .or_else(|| options.next().map(|(_, v)| v))
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .ok_or_else(|| format!("Supply a value for {name}."))
        };
        match name {
            "--model" | "-m" if release.is_none() => release = Some(next()?),
            "--effort" | "--reasoning-effort" if level.is_none() => level = Some(next()?),
            "-p" | "--single" if single.is_none() => single = Some(next()?),
            "--output-format" if output.is_none() => output = Some(next()?),
            "--session-id" | "-s" | "--resume" | "-r" if session.is_none() => {
                let id = next()?;
                if !trail::uuid(id) {
                    return Err("Give Grok the session UUID.".into());
                }
                let command = if matches!(name, "--resume" | "-r") {
                    "--resume"
                } else {
                    "--session-id"
                };
                session = Some((command, id.to_owned()));
            }
            "--permission-mode"
            | "--add-dir"
            | "--rules"
            | "--system-prompt"
            | "--system-prompt-file"
            | "--system-prompt-override"
            | "--sandbox"
            | "--allow"
            | "--deny"
            | "--tools"
            | "--disallowed-tools" => {
                let value = next()?;
                // Only known permission modes have a translation for other clients.
                portable &= name == "--permission-mode"
                    && crate::mode::Mode::claude(value)
                        .is_some_and(|m| m != crate::mode::Mode::Free);
                argv.extend([name.to_owned(), value.to_owned()]);
            }
            "--no-memory"
            | "--disable-web-search"
            | "--no-subagents"
            | "--fullscreen"
            | "--no-alt-screen"
            | "--verbatim"
                if value.is_none() =>
            {
                portable &= matches!(name, "--fullscreen" | "--no-alt-screen");
                argv.push(arg.to_owned());
            }
            _ if !arg.starts_with('-') && at + 1 == extra.len() => {
                if COMMANDS.contains(&arg) {
                    return Err("Use grok directly for client commands. Run vapor harness login grok to add a login. Put literal prompt text after --.".into());
                }
                prompt = &extra[extra.len() - 1..];
            }
            _ => return Err("Use each Grok session option once. Put the prompt after --.".into()),
        }
    }
    if single.is_some() && !prompt.is_empty() || single.is_none() && output.is_some() {
        return Err("Use -p with one prompt for single-turn output.".into());
    }
    if !accepts(release, level) {
        return Err("Choose grok-4.7 or grok-5-beta. Both accept low, medium, or high effort. Use xhigh for 4.7 or max for 5 Beta.".into());
    }
    if let Some(id) = release {
        argv.extend(["--model".into(), id.into()]);
    }
    if let Some(effort) = level {
        argv.extend(["--effort".into(), effort.into()]);
    }
    Ok(Options {
        flags: argv,
        portable,
        session,
        prompt,
        single,
        output,
        pin: release.and_then(GrokRelease::parse),
        level,
    })
}

/// Read only parsed options. Prompt text can itself contain --model or --effort.
pub(super) fn requested(args: &[String]) -> Result<(Option<GrokRelease>, Option<&str>), String> {
    let opts = options(None, args)?;
    Ok((opts.pin, opts.level))
}

/// Rank the logins for a direct command with the same options that will
/// reach the selected client. A literal prompt cannot choose a model.
pub fn choice(model: Option<&str>, extra: &[String]) -> Option<vapor_proto::dispatch::Started> {
    use vapor_proto::{
        dispatch::Started,
        home::{Effort, Family},
    };
    let opts = options(model, extra).ok()?;
    let effort = opts
        .level
        .and_then(|word| Effort::ALL.into_iter().find(|level| level.name() == word));
    let mut start = Started::new(Family::Grok, effort);
    start.release = opts.pin.map(|release| release.id().to_owned());
    Some(start)
}

/// Keep a session on Grok when another client could lose the person's
/// instructions, sandbox or tool restrictions. A new Grok process receives
/// those same arguments and environment. [limit.other-client]
pub fn can_switch_clients(extra: &[String]) -> bool {
    portable(extra, |name| {
        std::env::var_os(name).is_some_and(|v| !v.is_empty())
    })
}

fn portable(extra: &[String], inherited: impl Fn(&str) -> bool) -> bool {
    // Settings on the process can impose the same restrictions as flags.
    // Only check for presence. A handoff must never include these values.
    const LOCAL: &[&str] = &[
        "GROK_AGENT_HOST_EXECUTE_WORKFLOWS",
        "GROK_AUTO_PERMISSION_MODE",
        "GROK_DEFAULT_SELECTED_PERMISSION",
        "GROK_DISABLE_ZDR_INCOMPATIBLE_TOOLS",
        "GROK_MEMORY",
        "GROK_SANDBOX",
        "GROK_SANDBOX_AUTO_ALLOW_BASH",
        "GROK_SANDBOX_MASK_XDG_RUNTIME_SOCKETS",
        "GROK_SUBAGENTS",
        "GROK_SUBAGENTS_MAX_DEPTH",
        "GROK_WEB_FETCH",
        "GROK_WEB_FETCH_ALLOW_LOCAL",
        "GROK_WEB_FETCH_PROXY",
        "GROK_WRITE_FILE",
        "GROK_RESPECT_GITIGNORE",
        "GROK_GOAL",
        "GROK_LSP_TOOLS",
    ];
    !LOCAL.iter().copied().any(inherited) && options(None, extra).is_ok_and(|o| o.portable)
}

/// Keep settings but leave the conversation and one-shot prompt on their original login.
pub fn replacement(extra: &[String]) -> Option<Vec<String>> {
    options(None, extra)
        .ok()
        .filter(|o| o.single.is_none())
        .map(|o| o.flags)
}

pub fn resume_id(extra: &[String]) -> Option<String> {
    let (flag, id) = options(None, extra).ok()?.session?;
    (flag == "--resume").then_some(id)
}

pub(super) fn arguments(model: Option<&str>, extra: &[String]) -> Result<Vec<String>, String> {
    let Options {
        flags: mut argv,
        session,
        prompt,
        single,
        output,
        ..
    } = options(model, extra)?;
    let (flag, id) = session.unwrap_or_else(|| ("--session-id", trail::random_conversation_id()));
    argv.extend([flag.into(), id]);
    if let Some(format) = output {
        argv.extend(["--output-format".into(), format.to_owned()]);
    }
    if let Some(text) = single {
        argv.extend(["--single".into(), text.to_owned()]);
    } else if !prompt.is_empty() {
        argv.push("--".into());
        argv.extend_from_slice(prompt);
    }
    Ok(argv)
}

pub fn conversation(args: &[String]) -> Option<&str> {
    let args = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    args.windows(2).find_map(|a| {
        (matches!(a[0].as_str(), "--session-id" | "--resume") && trail::uuid(&a[1]))
            .then_some(a[1].as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_policy_checks_inherited_limits_and_leaves_prompt_text_alone() {
        let args = ["--permission-mode=plan", "--", "--sandbox"].map(String::from);
        assert!(portable(&args, |_| false));
        for key in [
            "GROK_SANDBOX",
            "GROK_AGENT_HOST_EXECUTE_WORKFLOWS",
            "GROK_DEFAULT_SELECTED_PERMISSION",
            "GROK_MEMORY",
            "GROK_DISABLE_ZDR_INCOMPATIBLE_TOOLS",
            "GROK_SANDBOX_MASK_XDG_RUNTIME_SOCKETS",
            "GROK_SUBAGENTS",
            "GROK_AUTO_PERMISSION_MODE",
            "GROK_WEB_FETCH",
            "GROK_WRITE_FILE",
            "GROK_RESPECT_GITIGNORE",
            "GROK_GOAL",
            "GROK_WEB_FETCH_PROXY",
        ] {
            assert!(!portable(&args, |name| name == key));
        }
        for arg in ["--permission-mode=unknown", "--rules=ask", "--no-memory"] {
            assert!(!portable(&[arg.into()], |_| false));
        }
    }

    #[test]
    fn grok_commands_are_never_sent_as_prompts() {
        for command in ["login", "whoami", "models", "usage", "logout"] {
            assert!(arguments(None, &[command.to_owned()]).is_err());
            let launch = arguments(None, &["--".to_owned(), command.to_owned()]).unwrap();
            assert_eq!(&launch[launch.len() - 2..], ["--", command]);
        }
        let single = [
            "--effort",
            "low",
            "-p",
            "one request",
            "--output-format=json",
        ]
        .map(String::from);
        let launch = arguments(None, &single).unwrap();
        assert!(
            launch
                .windows(2)
                .any(|words| words == ["--single", "one request"])
        );
        assert_eq!(requested(&launch).unwrap(), (None, Some("low")));
        assert!(replacement(&single).is_none());
        assert!(arguments(None, &["-p", "one", "--", "two"].map(String::from)).is_err());
    }

    #[test]
    fn grok_resolves_only_unpinned_starts_and_preserves_the_literal_prompt() {
        let literal = ["--", "--model", "grok-5-beta"].map(String::from);
        let open = arguments(None, &literal).unwrap();
        assert_eq!(open[0], "--session-id");
        assert_eq!(open[2..], literal);
        let explicit = arguments(Some("grok-4.7"), &["--effort=xhigh".into()]).unwrap();
        assert_eq!(explicit[..4], ["--model", "grok-4.7", "--effort", "xhigh"]);
        assert!(arguments(Some("grok-4.7"), &["--effort=max".into()]).is_err());
        assert!(arguments(Some("grok-5-beta"), &["--effort=xhigh".into()]).is_err());
        for bad in [
            "grok-4.6",
            "grok-4.7-fast",
            "grok-4.7@other",
            "grok-5-beta-paid",
        ] {
            assert!(arguments(Some(bad), &[]).is_err());
        }
    }

    #[test]
    fn prompt_models_require_an_exact_launch_id() {
        for bad in [
            vec!["--model", "auto"],
            vec!["--model=remote/grok-5-beta"],
            vec!["-m", "grok-5-beta", "-m", "grok-5-beta"],
            vec!["--effort", "ultra"],
            vec!["--resume", "last"],
            vec!["--leader-socket", "/tmp/x"],
            vec!["--agent", "other"],
        ] {
            assert!(
                arguments(
                    None,
                    &bad.into_iter().map(str::to_owned).collect::<Vec<_>>()
                )
                .is_err()
            );
        }
        let args = arguments(
            Some("grok-5-beta"),
            &["--effort=max", "--", "--model", "other"].map(String::from),
        )
        .unwrap();
        assert_eq!(
            &args[..5],
            ["--model", "grok-5-beta", "--effort", "max", "--session-id"]
        );
        assert!(conversation(&args).is_some());
        assert_eq!(&args[6..], ["--", "--model", "other"]);
    }
}
