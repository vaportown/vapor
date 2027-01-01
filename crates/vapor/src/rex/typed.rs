// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the person types opens in Rex, also when they type it in another terminal.
//!
//! In a pane of Rex a session runs right there. Anywhere else it gets a tab in Rex, and this
//! terminal says so in one line. A command that nobody watches runs where it is: in a script, in
//! a pipe, in an agent's session, and when the client opens no screen.

use crate::client::VaporClient;
use crate::onboarding::logins;
use std::io::{IsTerminal, Read};
use std::path::Path;
use std::process::Command;
use vapor_os::private_file;
use vapor_proto::home::{Client, HomeRequest};

const HERE: &str = "--here";
const OVER_SSH: &str =
    "Over SSH nobody would see Rex's window. Add `--here` to run in this terminal.";

/// Where a command of the person runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// In this terminal.
    Here,
    Rex,
    /// Rex's window is on a computer that the person doesn't sit at.
    Nowhere,
}

struct Around {
    /// The person typed the command and sees what it prints.
    typed: bool,
    in_rex: bool,
    /// An agent runs the command.
    in_a_session: bool,
    over_ssh: bool,
}

impl Around {
    fn look() -> Self {
        let seen = std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal();
        Self {
            typed: seen && vapor_os::process::typed_at_a_prompt(),
            in_rex: super::is_inside_rex(),
            in_a_session: crate::client::in_a_session(),
            over_ssh: std::env::var_os("SSH_CONNECTION").is_some(),
        }
    }

    fn place(&self, stays: bool) -> Place {
        if stays || !self.typed || self.in_rex || self.in_a_session {
            Place::Here
        } else if self.over_ssh {
            Place::Nowhere
        } else {
            Place::Rex
        }
    }
}

/// Where Vapor's own screen opens.
pub(crate) fn screen(here: bool) -> Result<Place, String> {
    match Around::look().place(here) {
        Place::Nowhere => Err(OVER_SSH.into()),
        place => Ok(place),
    }
}

/// Opens the session in Rex if it belongs there. Nothing means that it runs in this terminal.
pub(crate) async fn start(client: Client, args: &[String]) -> Option<Result<(), String>> {
    let around = Around::look();
    // The tab has Rex's variables, so it can't know which login this shell names.
    let stays =
        stays(client, args) || around.place(false) != Place::Here && names_a_login(client).await;
    match around.place(stays) {
        Place::Here => None,
        Place::Rex => Some(crate::home_link::run_in_rex(client, args.to_vec()).await),
        Place::Nowhere => Some(Err(OVER_SSH.into())),
    }
}

async fn names_a_login(client: Client) -> bool {
    let Ok(vapor) = VaporClient::from_env() else {
        return false;
    };
    logins::named_in_shell(&vapor, client).await.is_some()
}

/// Whether the words alone keep the command in this terminal.
fn stays(client: Client, args: &[String]) -> bool {
    let words = || args.iter().take_while(|word| *word != "--");
    // The daemon starts a session by its ID, in the pane that belongs to it.
    let opened_by_vapor = |word: &String| {
        let word = crate::compat::aliases::provider_flag(word).unwrap_or_else(|| word.clone());
        word == "--session" || word.starts_with("--session=")
    };
    words().any(|word| word == HERE || opened_by_vapor(word)) || !opens_a_screen(client, args)
}

/// Whether the client shows its screen, or prints something and ends. When a word can be read
/// both ways, the session runs in a tab that stays open, so nothing is lost.
fn opens_a_screen(client: Client, args: &[String]) -> bool {
    // `prompt` is true once a word was the prompt. After it no word is a command.
    let (mut prompt, mut may_be_a_value) = (false, false);
    for word in args.iter().take_while(|word| *word != "--") {
        let flag = word.split_once('=').map_or(word.as_str(), |(flag, _)| flag);
        if flag.starts_with('-') && flag.len() > 1 {
            if prints(client, flag.trim_start_matches('-')) {
                return false;
            }
            may_be_a_value = flag.len() == word.len();
            continue;
        }
        if !prompt && commands(client).contains(&word.as_str()) {
            return false;
        }
        prompt |= !may_be_a_value;
        may_be_a_value = false;
    }
    true
}

/// Only a fresh command with an optional prompt uses the saved model.
/// The native client owns its options, profiles, commands, and resumes.
pub(crate) fn fresh_subscription(client: Client, args: &[String]) -> bool {
    match args {
        [] => true,
        [text] => {
            !text.starts_with('-')
                && !matches!(text.as_str(), "resume" | "fork" | "help")
                && opens_a_screen(client, args)
        }
        _ => false,
    }
}

// [sessions.by-hand]
#[test]
fn native_options_commands_and_restores_keep_their_own_defaults() {
    for client in vapor_proto::ProviderKind::ALL.map(Client::subscription) {
        let fresh = |args: &[&str]| {
            fresh_subscription(
                client,
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        assert!(fresh(&[]));
        assert!(fresh(&["Review this project"]));
        for command in commands(client) {
            assert!(!fresh(&[command]), "{client:?} {command}");
        }
        for args in [
            &["resume"][..],
            &["fork"],
            &["help"],
            &["--resume"],
            &["--continue"],
            &["--model=sol"],
            &["-p", "work"],
            &["-c", "model_reasoning_effort=low"],
            &["resume", "--last"],
            &["--", "login"],
        ] {
            assert!(!fresh(args), "{client:?} {args:?}");
        }
    }
}

/// Whether the client only prints its help or its version. It needs no session for that.
pub(crate) fn asks_the_client(args: &[String]) -> bool {
    let words = ["-h", "--help", "-v", "-V", "--version"];
    let mut args = args.iter().take_while(|word| *word != "--");
    args.any(|word| words.contains(&word.as_str()))
}

/// Whether the client prints something and ends when it gets this option, named without dashes.
fn prints(client: Client, option: &str) -> bool {
    let own: &[&str] = match client {
        Client::Claude => &["p", "print", "bg", "background", "desktop"],
        // Its `-p` names a profile.
        Client::Codex => &[],
        Client::Grok => &["p", "single"],
        Client::Antigravity => &["p", "print", "prompt", "hub"],
        Client::OpenCode => &[],
    };
    own.contains(&option)
}

/// The client's own commands that print something and end, or that serve another program. They
/// are in its `--help`.
pub(crate) fn commands(client: Client) -> &'static [&'static str] {
    match client {
        Client::Claude => &[
            "accept-program",
            "agents",
            "attach",
            "auth",
            "auto-mode",
            "config",
            "doctor",
            "gateway",
            "import",
            "install",
            "kill",
            "logs",
            "mcp",
            "plugin",
            "plugins",
            "purge",
            "respawn",
            "rm",
            "setup-token",
            "stop",
            "ultrareview",
            "update",
            "upgrade",
        ],
        Client::Codex => &[
            "agents",
            "app",
            "app-server",
            "archive",
            "completion",
            "debug",
            "delete",
            "doctor",
            "e",
            "exec",
            "exec-server",
            "features",
            "help",
            "login",
            "logout",
            "mcp",
            "migrate-nfs-db",
            "migrate-rollouts",
            "plugin",
            "queue",
            "remote-control",
            "review",
            "sandbox",
            "unarchive",
            "update",
        ],
        Client::Grok => vapor_providers::grok::COMMANDS,
        Client::Antigravity => &[
            "acp",
            "agent",
            "agents",
            "agentview",
            "changelog",
            "conversations",
            "help",
            "install",
            "login",
            "logout",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "server",
            "update",
            "usage",
        ],
        // Vapor reads these words itself, and asks only about a session.
        Client::OpenCode => &[],
    }
}

/// `vapor rex typed FILE`, in the tab that the daemon opened. The file holds what the person
/// typed. This program becomes that command, so an update of Vapor starts it again the same way.
pub(crate) fn run_in_tab(file: &Path) -> Result<(), String> {
    const GONE: &str = "The command for this tab is gone. Type it here again.";
    let typed = read(file).ok_or(GONE)?;
    // Nobody else needs it.
    let _ = std::fs::remove_file(file);
    let HomeRequest::Run { client, args, .. } = typed else {
        return Err(GONE.into());
    };
    let error = match vapor_os::update::running_program() {
        Ok(vapor) => vapor_os::update::exec(&mut command(&vapor, client, &args)),
        Err(error) => error,
    };
    Err(format!("Vapor couldn't start the session: {error}"))
}

fn read(file: &Path) -> Option<HomeRequest> {
    // The longest command fits, also when JSON writes each letter in six.
    const LIMIT: u64 = 1024 * 1024;
    let file = private_file::open_regular(file).ok()?;
    if !private_file::owned_private_regular(&file).ok()? {
        return None;
    }
    let mut json = Vec::new();
    file.take(LIMIT).read_to_end(&mut json).ok()?;
    serde_json::from_slice(&json).ok()
}

/// With `--here`, so that the command never opens another tab.
fn command(vapor: &Path, client: Client, args: &[String]) -> Command {
    let mut command = Command::new(vapor);
    command.arg(client.name().to_lowercase()).arg(HERE);
    // Connection starts never enter Rex through this path. Keep the
    // original ordinary choice if the tab opens after a default changed.
    if client != Client::OpenCode
        && !args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--subscription")
    {
        command.arg("--subscription");
    }
    command.args(args);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::home::Client::{Antigravity, Claude, Codex, OpenCode};

    fn words(line: &[&str]) -> Vec<String> {
        line.iter().map(|word| (*word).to_owned()).collect()
    }

    // [sessions.by-hand]
    #[test]
    fn a_typed_command_opens_in_rex_unless_it_belongs_here() {
        let place = |typed, in_rex, in_a_session, over_ssh, stays| {
            let around = Around {
                typed,
                in_rex,
                in_a_session,
                over_ssh,
            };
            around.place(stays)
        };
        assert_eq!(place(true, false, false, false, false), Place::Rex);
        // Nobody sees Rex's window there.
        assert_eq!(place(true, false, false, true, false), Place::Nowhere);
        for over_ssh in [false, true] {
            // `--here`, a pane of Rex, an agent's session, and a script or a pipe.
            assert_eq!(place(true, false, false, over_ssh, true), Place::Here);
            assert_eq!(place(true, true, false, over_ssh, false), Place::Here);
            assert_eq!(place(true, false, true, over_ssh, false), Place::Here);
            assert_eq!(place(false, false, false, over_ssh, false), Place::Here);
        }
    }

    // [sessions.by-hand]
    #[test]
    fn only_a_command_with_a_screen_opens_in_rex() {
        for (client, line) in [
            (Claude, &[][..]),
            (Claude, &["--model", "opus"]),
            (Claude, &["--resume"]),
            (Claude, &["hello"]),
            // The second word of a prompt that has no quotes is the name of a command.
            (Claude, &["please", "update", "the docs"]),
            (Claude, &["--", "-p"]),
            (Codex, &["resume", "--last"]),
            (Codex, &["fork"]),
            (Codex, &["-p", "work"]),
            (Codex, &["-m", "gpt-6", "Fix the build"]),
            (Antigravity, &["--prompt-interactive", "Fix it"]),
            (Antigravity, &["--resume"]),
            (OpenCode, &["--model", "qwen/coder"]),
        ] {
            assert!(!stays(client, &words(line)), "{client:?} {line:?}");
        }
        for (client, line) in [
            (Claude, &["-p", "What is this?"][..]),
            (Claude, &["--model", "opus", "--print"]),
            (Claude, &["--print=x"]),
            (Claude, &["mcp", "list"]),
            (Claude, &["--model", "opus", "update"]),
            (Codex, &["-m", "gpt-6", "exec", "Fix the build"]),
            (Codex, &["login"]),
            (Antigravity, &["--prompt=Fix it"]),
            (Antigravity, &["models"]),
        ] {
            assert!(stays(client, &words(line)), "{client:?} {line:?}");
        }
        for client in Client::ALL {
            for line in [
                &["--here"][..],
                &["--task", "session-1"],
                &["--task=session-1"],
                &["--session", "session-1"],
            ] {
                assert!(stays(client, &words(line)), "{client:?} {line:?}");
            }
            // After a bare `--` the words belong to the client.
            assert!(!stays(client, &words(&["--", "--here"])));
        }
    }

    #[test]
    fn a_client_answers_for_itself_before_a_bare_separator() {
        for line in [
            &["--help"][..],
            &["-h"],
            &["-v"],
            &["-V"],
            &["--here", "--version"],
            &["mcp", "add", "--help"],
        ] {
            assert!(asks_the_client(&words(line)), "{line:?}");
        }
        for line in [
            &[][..],
            &["help"],
            &["what does --help do"],
            &["--verbose"],
            &["--", "--help"],
        ] {
            assert!(!asks_the_client(&words(line)), "{line:?}");
        }
    }

    #[test]
    fn the_tab_gets_the_same_words_and_leaves_no_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("typed");
        let args = words(&["--model", "opus", "it's $HOME; `ls`\n\"now\" \\", ""]);
        for client in Client::ALL {
            let typed = HomeRequest::Run {
                client,
                args: args.clone(),
                folder: "/src/api".into(),
            };
            let json = serde_json::to_vec(&typed).unwrap();
            vapor_telemetry::fsutil::write_private_atomic(&file, &json).unwrap();
            assert_eq!(read(&file), Some(typed));

            let tab = command(Path::new("/bin/vapor"), client, &args);
            assert_eq!(tab.get_program(), "/bin/vapor");
            let got: Vec<_> = tab.get_args().map(|arg| arg.to_str().unwrap()).collect();
            assert_eq!(got[0], client.name().to_lowercase());
            assert_eq!(got[1], "--here");
            // [sessions.by-hand] A subscription forwarded to a tab stays a
            // subscription even if a paid default appears before the tab opens.
            if client == OpenCode {
                assert_eq!(got[2..], args);
            } else {
                assert_eq!(got[2], "--subscription");
                assert_eq!(got[3..], args);
                for args in [words(&["--subscription"]), words(&["--", "--subscription"])] {
                    let tab = command(Path::new("/bin/vapor"), client, &args);
                    let mut words = tab.get_args().skip(2);
                    assert_eq!(words.next().unwrap(), "--subscription");
                    assert_ne!(words.next(), Some(std::ffi::OsStr::new("--subscription")));
                }
            }
        }
        // Nothing starts from a file that says something else, and the file goes all the same.
        vapor_telemetry::fsutil::write_private_atomic(&file, br#"{"do":"show"}"#).unwrap();
        assert!(
            run_in_tab(&file)
                .unwrap_err()
                .contains("Type it here again")
        );
        assert!(!file.exists());
        assert!(
            run_in_tab(&file)
                .unwrap_err()
                .contains("Type it here again")
        );
    }
}
