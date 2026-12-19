// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Launch OpenCode outside the subscription pool. Only OpenCode performs
//! sign-in. Its prompts and the terminal session inherit the person's TTY.
mod install;

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use vapor_os::{command_output, private_file};

const USAGE: &str = "usage: vapor opencode [install | login | logout | models | usage | --model <organization/model>]";
const POLICY: &str = include_str!("opencode/policy.json");

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Install,
    Login,
    Logout,
    Models,
    Usage,
    Start(Option<String>),
    Help,
}

pub(super) fn parse(args: Vec<String>) -> Result<Action, String> {
    match args.as_slice() {
        [] => Ok(Action::Start(None)),
        [op] => match op.as_str() {
            "install" => Ok(Action::Install),
            "login" => Ok(Action::Login),
            "logout" => Ok(Action::Logout),
            "models" => Ok(Action::Models),
            "usage" => Ok(Action::Usage),
            "--help" | "-h" => Ok(Action::Help),
            _ => Err(USAGE.into()),
        },
        [flag, id] if flag == "--model" && valid_model(id) => Ok(Action::Start(Some(id.clone()))),
        _ => Err(USAGE.into()),
    }
}

fn valid_model(id: &str) -> bool {
    id.len() <= 160
        && !matches!(id, "openrouter/auto" | "openrouter/free")
        && id.split_once('/').is_some_and(|(org, name)| {
            [org, name].iter().all(|part| {
                part.as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c))
            })
        })
}

fn catalog(bytes: &[u8]) -> Vec<String> {
    let mut ids: Vec<_> = bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok()?.strip_prefix("openrouter/"))
        .filter(|id| valid_model(id))
        .map(str::to_owned)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn ask(message: &str) -> Result<String, String> {
    eprint!("{message} ");
    io::stderr().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_owned())
}

fn confirm(message: &str) -> Result<bool, String> {
    Ok(matches!(
        ask(message)?.to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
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
            eprintln!("\nOpenRouter · {}–{} of {}", offset + 1, end, matches.len());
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
    fn command(&self, model: Option<&str>) -> Command {
        let mut config: serde_json::Value =
            serde_json::from_str(POLICY).expect("bundled OpenCode policy");
        if let Some(id) = model {
            config["model"] = format!("openrouter/{id}").into();
            config["agents"]["build"]["model"] = config["model"].clone();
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
            cmd.env(key, self.root.join(dir));
        }
        cmd.env("OPENCODE_DISABLE_PROJECT_CONFIG", "1")
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
            .env("OPENCODE_DISABLE_CLAUDE_CODE", "1")
            .env("OPENCODE_CONFIG_CONTENT", config.to_string());
        cmd
    }

    fn models(&self) -> Result<Vec<String>, String> {
        let start = Instant::now();
        let mut cmd = self.command(None);
        cmd.current_dir(&self.root).args(["models", "--standalone"]);
        let output = command_output::capture(&mut cmd, 2 * 1024 * 1024, || {
            start.elapsed() >= Duration::from_secs(60)
        })
        .map_err(|e| {
            format!("Could not list OpenRouter models ({e}). Retry vapor opencode models.")
        })?;
        if !output.status.success() {
            return Err(
                "OpenCode could not list models. Run vapor opencode login to check your sign-in."
                    .into(),
            );
        }
        Ok(catalog(&output.stdout))
    }

    fn usage(&self) -> Result<(), String> {
        eprintln!(
            "OpenCode estimates for this profile over the last 7 days.\nCheck charges at https://openrouter.ai/activity\nManage credits at https://openrouter.ai/settings/credits"
        );
        let status = self
            .command(None)
            .current_dir(&self.root)
            .args(["stats", "--standalone", "--cost", "--models", "--days", "7"])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("OpenCode could not read usage for this profile.".into());
        }
        Ok(())
    }

    fn auth(&self, login: bool) -> Result<(), String> {
        if login {
            eprintln!(
                "OpenCode stores your OpenRouter key in a separate profile.\nCreate a separate key at https://openrouter.ai/settings/keys\nSet a credit limit. Choose Weekly to reset it each Monday at 00:00 UTC.\nRequests in progress can exceed the limit.\nEnter the key only at OpenCode’s prompt."
            );
        } else {
            eprintln!(
                "Choose the account to remove from this profile.\nRevoke the key at https://openrouter.ai/settings/keys"
            );
        }
        let action = if login { "login" } else { "logout" };
        let status = self
            .command(None)
            .current_dir(&self.root)
            .args(["auth", action, "openrouter", "--standalone"])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!(
                "OpenCode did not finish. Retry vapor opencode {action}."
            ));
        }
        Ok(())
    }

    fn launch(&self, model: &str) -> Command {
        let mut cmd = self.command(Some(model));
        cmd.arg("--standalone");
        cmd
    }

    // spec[impl routing.filter.extra-billing]
    fn start(&self, requested: Option<String>) -> Result<i32, String> {
        eprintln!(
            "OpenRouter · OpenCode {}\nReading the OpenCode model list…",
            install::VERSION
        );
        let mut ids = self.models()?;
        if ids.is_empty() {
            if !confirm("No OpenRouter models found. Connect in OpenCode? [y/N]")? {
                return Ok(0);
            }
            self.auth(true)?;
            ids = self.models()?;
        }
        if ids.is_empty() {
            return Err(NO_MODELS.into());
        }
        let model = match requested {
            Some(id) if ids.contains(&id) => id,
            Some(_) => {
                return Err(
                    "That model is unavailable. Run vapor opencode models to choose another."
                        .into(),
                );
            }
            None => match choose(&ids, ask)? {
                Some(id) => id.to_owned(),
                None => return Ok(0),
            },
        };
        eprintln!(
            "\nOpenRouter · {model}\nPrompts and code can reach OpenRouter and its model hosts.\nOpenRouter bills your account, including retries.\nCheck credits at https://openrouter.ai/settings/credits\nA listed model may require additional access.\nReview tool requests in OpenCode. Vapor leaves rotation and follow-ups off.\nRun vapor opencode usage to check estimates."
        );
        if !confirm("Start in this folder? [y/N]")? {
            return Ok(0);
        }
        let mut cmd = self.launch(&model);
        Err(format!(
            "Could not start OpenCode. Run vapor opencode install. ({})",
            vapor_os::update::exec(&mut cmd)
        ))
    }
}

const NO_MODELS: &str =
    "No OpenRouter models found. Check connectivity and run vapor opencode login.";

fn root() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Set HOME to an absolute path before running vapor opencode.")?;
    let root = home.join(".local/share/vapor-opencode");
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
    io::stderr().is_terminal() && install::release().is_ok()
}

pub(super) fn run(action: Action) -> Result<i32, String> {
    if action == Action::Help {
        println!(
            "{USAGE}\nRun vapor opencode in a terminal to set up OpenRouter and select a model.\nOpenCode handles sign-in and tool approvals. Use OpenRouter to manage spending."
        );
        return Ok(0);
    }
    crate::client::require_person_context("OpenCode")?;
    if !matches!(action, Action::Install | Action::Models | Action::Usage)
        && !(io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal())
    {
        return Err("Run vapor opencode in an interactive terminal.".into());
    }
    let release = install::release()?;
    let root = root()?;
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let binary = match release.find(&root, &paths)? {
        Some(path) => path,
        None if action == Action::Install => release.install(&root)?,
        None if matches!(action, Action::Start(_)) => {
            if !confirm(&format!(
                "Install OpenCode {} from GitHub for OpenRouter? [y/N]",
                install::VERSION
            ))? {
                return Ok(0);
            }
            release.install(&root)?
        }
        None => {
            return Err("Run vapor opencode install to get the supported OpenCode release.".into());
        }
    };
    let profile = Profile { binary, root };
    match action {
        Action::Start(id) => return profile.start(id),
        Action::Models => {
            let ids = profile.models()?;
            if ids.is_empty() {
                return Err(NO_MODELS.into());
            }
            for id in ids {
                println!("{id}");
            }
        }
        Action::Usage => profile.usage()?,
        Action::Login | Action::Logout => profile.auth(action == Action::Login)?,
        Action::Install => println!(
            "OpenCode {} is ready. Run vapor opencode.",
            install::VERSION
        ),
        Action::Help => unreachable!(),
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_openrouter_models_reach_the_terminal() {
        let raw = b"openrouter/z/y:free\nopenrouter/a/b\nopenrouter/z/y:free\nother/c/d\n\
                    openrouter/b/\x1b[1m\nopenrouter/c/d#high\nopenrouter/../x\nopenrouter/foo/../../a\n\
                    openrouter/auto\nopenrouter/openrouter/auto\nopenrouter/openrouter/free\n";
        assert_eq!(catalog(raw), ["a/b", "z/y:free"]);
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

    // spec[test harness.credentials.untouched]
    // spec[test routing.filter.extra-billing]
    #[test]
    fn new_session_pins_openrouter_without_automatic_permissions_or_prompt() {
        let profile = Profile {
            binary: "opencode".into(),
            root: "profile".into(),
        };
        let cmd = profile.launch("lab/model");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--standalone"]);
        let env = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
        assert!(!env.contains_key("OPENROUTER_API_KEY"));
        let config: serde_json::Value =
            serde_json::from_str(env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(config["model"], "openrouter/lab/model");
        assert_eq!(config["agents"]["build"]["model"], config["model"]);
        assert_eq!(config["agents"]["title"]["disabled"], true);
        let policies = config["policies"].as_array().unwrap();
        for action in [
            "experimental.tool.auto",
            "experimental.permission.save",
            "plugin.use",
            "mcp.use",
        ] {
            assert!(
                policies.iter().any(|p| p["action"] == action
                    && p["resource"] == "*"
                    && p["effect"] == "deny")
            );
        }
        assert_eq!(config["permissions"][0]["effect"], "ask");
    }
}
