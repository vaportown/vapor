// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a client may do before it asks: its permission mode.
//!
//! The person chooses it with an option or inside the client. Each client has its own words
//! for it, on its command line and in its record.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::Range;
use vapor_proto::ProviderKind::{self, Antigravity, Claude, Codex, Grok};

/// Codex's bounded native reviewer launch options.
///
/// The sandbox is set as a config override, not with `--sandbox`. Codex 0.179 refuses to
/// fork a thread started with `--sandbox` ("The server did not confirm the requested fork
/// permissions or directories"), so its side chats never open. The override gives the
/// same workspace sandbox.
pub const CODEX_AUTO_REVIEW_ARGS: [&str; 6] = codex(WORKSPACE, "on-request", AUTO_REVIEW);

/// Claude Code's native automatic permission mode.
pub const CLAUDE_AUTO_REVIEW_ARGS: [&str; 2] = ["--permission-mode", "auto"];

/// Antigravity's native automatic execution mode.
pub const ANTIGRAVITY_AUTO_REVIEW_ARGS: [&str; 2] = ["--mode", "auto"];

/// Every client has this option for one more folder. As two words, Claude Code would take the
/// words after them for folders too.
pub const ADD_FOLDER: &str = "--add-dir=";

const WORKSPACE: &str = r#"sandbox_mode="workspace-write""#;
const READ_ONLY: &str = r#"sandbox_mode="read-only""#;
const AUTO_REVIEW: &str = r#"approvals_reviewer="auto_review""#;
pub(crate) const PERSON: &str = r#"approvals_reviewer="user""#;

const fn codex(
    sandbox: &'static str,
    ask: &'static str,
    reviewer: &'static str,
) -> [&'static str; 6] {
    ["-c", sandbox, "--ask-for-approval", ask, "-c", reviewer]
}

const CODEX_READS: [&str; 6] = codex(READ_ONLY, "on-request", PERSON);
const CODEX_REFUSES: [&str; 6] = codex(READ_ONLY, "never", PERSON);
const CODEX_EDITS: [&str; 6] = codex(WORKSPACE, "on-request", PERSON);

/// A permission mode that at least one client has. A later one may do more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Plans, and changes nothing.
    Plan,
    /// Reads, and changes nothing. Codex's sandbox for it.
    Read,
    /// Refuses what it would have to ask about. Claude Code's `dontAsk`.
    Refuse,
    /// Asks before each change.
    Ask,
    /// Edits files, and asks about the rest.
    Edit,
    /// The client's own review answers.
    Auto,
    /// Never asks. Vapor never puts a client into it.
    Free,
}

impl Mode {
    /// Whether nothing may change a file while the session is in it.
    pub fn only_reads(self) -> bool {
        matches!(self, Self::Plan | Self::Read)
    }

    /// Claude Code's own word, from its command line or its record.
    pub fn claude(word: &str) -> Option<Self> {
        Some(match word {
            "plan" => Self::Plan,
            "dontAsk" => Self::Refuse,
            "default" | "manual" => Self::Ask,
            "acceptEdits" => Self::Edit,
            "auto" => Self::Auto,
            "bypassPermissions" => Self::Free,
            _ => return None,
        })
    }

    /// Antigravity's own word, from its command line or the foot of its screen.
    pub fn antigravity(word: &str) -> Option<Self> {
        Some(match word {
            "plan" => Self::Plan,
            "accept-edits" => Self::Edit,
            "auto" => Self::Auto,
            _ => return None,
        })
    }

    /// The settings in a row of Codex's record. A profile that the person wrote says nothing
    /// unless it only reads: no option of Vapor's could give it back.
    pub fn codex(row: &Value) -> Option<Self> {
        if row["collaboration_mode"]["mode"] == "plan" {
            return Some(Self::Plan);
        }
        let own = row["active_permission_profile"]["id"].as_str();
        let old = row["sandbox_policy"]["type"].as_str();
        let files = &row["permission_profile"]["file_system"];
        let writes = files["entries"]
            .as_array()
            .filter(|_| files["type"] == "restricted")
            .map(|all| all.iter().any(|entry| entry["access"] == "write"));
        if own == Some(":read-only") || old == Some("read-only") || writes == Some(false) {
            return Some(Self::Read);
        }
        let all = row["permission_profile"]["type"] == "disabled";
        match own {
            Some(":danger-full-access") => Some(Self::Free),
            None if all || old == Some("danger-full-access") => Some(Self::Free),
            Some(":workspace") => Some(Self::edits(&row["approvals_reviewer"])),
            None if writes == Some(true) || old == Some("workspace-write") => {
                Some(Self::edits(&row["approvals_reviewer"]))
            }
            _ => None,
        }
    }

    fn edits(reviewer: &Value) -> Self {
        match reviewer.as_str() {
            Some("auto_review" | "guardian_subagent") => Self::Auto,
            _ => Self::Edit,
        }
    }

    /// The mode that these arguments name. Codex's sandbox alone says it there.
    pub fn of(kind: ProviderKind, args: &[String]) -> Option<Self> {
        let (mut mode, mut free, mut auto) = (None, false, false);
        for (_, name, value) in options(kind, args) {
            let value = value.trim().trim_matches(['"', '\'']);
            match (kind, name) {
                (Claude | Grok, "--permission-mode") => mode = Self::claude(value),
                (Antigravity, "--mode") => mode = Self::antigravity(value),
                (Antigravity, "--dangerously-skip-permissions") => free = !agy_false(value),
                (Codex, "sandbox_mode") => {
                    mode = match value {
                        "read-only" => Some(Self::Read),
                        "workspace-write" => Some(Self::Edit),
                        "danger-full-access" => Some(Self::Free),
                        _ => None,
                    }
                }
                (Codex, "approvals_reviewer") => auto = value == "auto_review",
                (Codex, "--approve-for-me" | "--not-so-yolo") => {
                    (mode, auto) = (Some(Self::Edit), true)
                }
                (_, name) if name.starts_with("--dangerously") || name == "--yolo" => free = true,
                _ => {}
            }
        }
        match mode {
            // It beats a mode that stands beside it, before it or after it.
            _ if free => Some(Self::Free),
            Some(Self::Edit) if auto => Some(Self::Auto),
            mode => mode,
        }
    }

    /// The options that start `kind` in this mode, or in the nearest one that may do less.
    /// None for a mode that `kind` has no word for.
    pub fn args(self, kind: ProviderKind) -> &'static [&'static str] {
        match (kind, self) {
            (_, Self::Free) | (Antigravity, Self::Ask) => &[],
            (Grok, Self::Auto) => &["--permission-mode", "auto"],
            (Claude | Grok, Self::Plan | Self::Read) => &["--permission-mode", "plan"],
            (Claude | Grok, Self::Refuse) => &["--permission-mode", "dontAsk"],
            (Claude | Grok, Self::Ask) => &["--permission-mode", "default"],
            (Claude | Grok, Self::Edit) => &["--permission-mode", "acceptEdits"],
            (Claude, Self::Auto) => &CLAUDE_AUTO_REVIEW_ARGS,
            (Antigravity, Self::Plan | Self::Read | Self::Refuse) => &["--mode", "plan"],
            (Antigravity, Self::Edit) => &["--mode", "accept-edits"],
            (Antigravity, Self::Auto) => &ANTIGRAVITY_AUTO_REVIEW_ARGS,
            (Codex, Self::Plan | Self::Read | Self::Ask) => &CODEX_READS,
            (Codex, Self::Refuse) => &CODEX_REFUSES,
            (Codex, Self::Edit) => &CODEX_EDITS,
            (Codex, Self::Auto) => &CODEX_AUTO_REVIEW_ARGS,
        }
    }
}

/// Takes every option about the mode out of `args`. Claude Code keeps the right to go on
/// without questions, which the person can still pick inside it.
pub fn without(kind: ProviderKind, args: &mut Vec<String>) {
    let found: Vec<_> = options(kind, args)
        .into_iter()
        .map(|(place, name, _)| (place, name == "--dangerously-skip-permissions"))
        .collect();
    for (place, skips) in found.into_iter().rev() {
        let left =
            (skips && kind == Claude).then(|| "--allow-dangerously-skip-permissions".to_owned());
        args.splice(place, left);
    }
}

/// Where `args` say something about the mode.
pub fn places<S: AsRef<str>>(kind: ProviderKind, args: &[S]) -> Vec<Range<usize>> {
    options(kind, args)
        .into_iter()
        .map(|(place, ..)| place)
        .collect()
}

/// Whether the person's options leave permissions to Vapor.
pub fn left_open(kind: ProviderKind, args: &[String]) -> bool {
    let other: &[&str] = match kind {
        Claude => &[
            "--allow-dangerously-skip-permissions",
            "--safe-mode",
            "--restricted",
        ],
        Codex => &["--profile", "-p"],
        Grok if !crate::grok::can_switch_clients(args) => return false,
        Antigravity | Grok => &[],
    };
    let mut own = args.iter().take_while(|arg| arg.as_str() != "--");
    options(kind, args).is_empty()
        && !own.any(|arg| {
            other.iter().any(|name| {
                let rest = arg.strip_prefix(name);
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('=') || *name == "-p")
            })
        })
}

/// What Antigravity opens, and which options set its permissions.
#[derive(Default)]
pub struct AgyArguments<'a> {
    pub conversation: Option<&'a str>,
    pub opens: bool,
    modes: Vec<(Range<usize>, &'static str, &'a str)>,
}

// Antigravity parses boolean options with Go's strconv.ParseBool.
fn agy_false(value: &str) -> bool {
    matches!(value, "0" | "f" | "F" | "false" | "False" | "FALSE")
}

/// [usage.actions] Antigravity accepts one or two dashes. A value can look
/// like another option, even `--`. Keep only the words for a replacement.
pub fn agy_arguments<S: AsRef<str>>(args: &[S], mut keep: impl FnMut(&S)) -> AgyArguments<'_> {
    let mut parsed = AgyArguments::default();
    let mut continues = false;
    let mut at = 0;
    while let Some(arg) = args.get(at).map(AsRef::as_ref) {
        if arg == "--" {
            break;
        }
        let first = at;
        at += 1;
        let flag = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-'))
            .unwrap_or_default();
        let (name, inline) = flag
            .split_once('=')
            .map_or((flag, None), |(name, value)| (name, Some(value)));
        let mut value = || {
            inline.or_else(|| {
                let word = args.get(at)?;
                at += 1;
                Some(word.as_ref())
            })
        };
        match name {
            "conversation" | "resume" | "r" => {
                parsed.conversation = value();
                // Leave a missing ID for the client to report.
                parsed.opens = true;
                continue;
            }
            "c" | "continue" => {
                continues = !inline.is_some_and(agy_false);
                continue;
            }
            "i" | "prompt-interactive" | "p" | "print" | "prompt" => {
                value();
                continue;
            }
            "mode" => {
                let mode = value().unwrap_or_default();
                parsed.modes.push((first..at, "--mode", mode));
            }
            "dangerously-skip-permissions" => {
                parsed.modes.push((
                    first..at,
                    "--dangerously-skip-permissions",
                    inline.unwrap_or_default(),
                ));
            }
            "add-dir" | "agent" | "effort" | "hub-port" | "input-format" | "json-schema"
            | "log-file" | "model" | "output-format" | "print-timeout" | "project" | "settings" => {
                value();
            }
            _ => {}
        }
        args[first..at].iter().for_each(&mut keep);
    }
    parsed.opens |= continues;
    parsed
}

/// What `args` say about the mode: where, and the name and the value of the option or of
/// Codex's setting.
fn options<S: AsRef<str>>(kind: ProviderKind, args: &[S]) -> Vec<(Range<usize>, &str, &str)> {
    if kind == Antigravity {
        return agy_arguments(args, |_| {}).modes;
    }
    let args: Vec<_> = args
        .iter()
        .map(AsRef::as_ref)
        .take_while(|arg| *arg != "--")
        .collect();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(&arg) = args.get(at) {
        // `--name value`, `--name=value`, and Codex's short `-nvalue`.
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ if kind == Codex
                && arg.len() > 2
                && ["-c", "-s", "-a"].iter().any(|name| arg.starts_with(name)) =>
            {
                let (name, value) = arg.split_at(2);
                (name, Some(value.strip_prefix('=').unwrap_or(value)))
            }
            _ => (arg, None),
        };
        let words = if joined.is_some() { 1 } else { 2 };
        let value = joined.unwrap_or_else(|| args.get(at + 1).copied().unwrap_or_default());
        let (words, option) = match (kind, name) {
            (Claude | Grok, "--permission-mode") => (words, Some((name, value))),
            (Codex, "--sandbox" | "-s") => (words, Some(("sandbox_mode", value))),
            (Codex, "--ask-for-approval" | "-a") => (words, Some(("approval_policy", value))),
            (Codex, "-c" | "--config") => {
                let (key, value) = value.split_once('=').unwrap_or_default();
                let key = key.trim().trim_matches(['"', '\'']);
                let known = ["sandbox_mode", "approval_policy", "approvals_reviewer"];
                (words, known.contains(&key).then_some((key, value)))
            }
            (Claude | Grok, "--dangerously-skip-permissions")
            | (
                Codex,
                "--approve-for-me"
                | "--not-so-yolo"
                | "--full-auto"
                | "--yolo"
                | "--dangerously-bypass-approvals-and-sandbox",
            ) => (1, Some((name, ""))),
            _ => (1, None),
        };
        let end = args.len().min(at + words);
        if let Some((name, value)) = option {
            found.push((at..end, name, value));
        }
        at = end;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Mode; 7] = [
        Mode::Plan,
        Mode::Read,
        Mode::Refuse,
        Mode::Ask,
        Mode::Edit,
        Mode::Auto,
        Mode::Free,
    ];

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    // [approvals.judge] [sessions.options]
    #[test]
    fn antigravity_reads_the_mode_only_in_option_position() {
        for name in ["-mode", "--mode"] {
            let mut args = words("-i --mode=auto --settings --mode=plan");
            assert!(left_open(Antigravity, &args));
            assert_eq!(Mode::of(Antigravity, &args), None);
            args.extend([
                name.into(),
                "plan".into(),
                "--".into(),
                "--mode=auto".into(),
            ]);
            assert_eq!(Mode::of(Antigravity, &args), Some(Mode::Plan));
            without(Antigravity, &mut args);
            assert_eq!(
                args,
                words("-i --mode=auto --settings --mode=plan -- --mode=auto")
            );
            let literal = words(&format!("--prompt-interactive -- {name}=plan"));
            assert_eq!(Mode::of(Antigravity, &literal), Some(Mode::Plan));
        }
        let mut args = words(
            "-inspect --mode plan --dangerously-skip-permissions -dangerously-skip-permissions=false",
        );
        assert_eq!(Mode::of(Antigravity, &args), Some(Mode::Plan));
        without(Antigravity, &mut args);
        assert_eq!(args, words("-inspect"));
    }

    /// A client that is started in a mode is read back in it, or in one that may do less.
    #[test]
    fn a_mode_that_goes_to_another_client_never_grows() {
        for kind in ProviderKind::ALL {
            for mode in ALL {
                let args: Vec<_> = mode.args(kind).iter().map(|s| s.to_string()).collect();
                let given = Mode::of(kind, &args);
                match mode {
                    Mode::Free => assert_eq!(given, None),
                    Mode::Plan | Mode::Read => assert!(given.unwrap().only_reads()),
                    Mode::Ask if kind == Antigravity => assert_eq!(given, None),
                    Mode::Ask | Mode::Refuse if !matches!(kind, Claude | Grok) => {
                        assert!(given.unwrap().only_reads())
                    }
                    _ => assert_eq!(given, Some(mode)),
                }
                let mut rest = args.clone();
                without(kind, &mut rest);
                assert!(rest.is_empty(), "{rest:?}");
            }
        }
    }

    #[test]
    fn the_mode_among_other_options_is_found_and_taken_out() {
        for (kind, line, mode, rest) in [
            (
                Claude,
                "--verbose --permission-mode plan -- --permission-mode auto",
                Some(Mode::Plan),
                "--verbose -- --permission-mode auto",
            ),
            (
                Claude,
                "--permission-mode=auto --permission-mode=plan",
                Some(Mode::Plan),
                "",
            ),
            // Seen in 2.1.357: it wins on either side of a mode.
            (
                Claude,
                "--dangerously-skip-permissions --permission-mode plan",
                Some(Mode::Free),
                "--allow-dangerously-skip-permissions",
            ),
            (
                Claude,
                "--allow-dangerously-skip-permissions",
                None,
                "--allow-dangerously-skip-permissions",
            ),
            (
                Codex,
                "-s read-only -c model=sandbox_mode -a never resume x",
                Some(Mode::Read),
                "-c model=sandbox_mode resume x",
            ),
            (
                Codex,
                "--sandbox=workspace-write --config approvals_reviewer=auto_review",
                Some(Mode::Auto),
                "",
            ),
            (Codex, "--approve-for-me", Some(Mode::Auto), ""),
            (
                Codex,
                "-c=sandbox_mode=read-only -auntrusted -cmodel=x",
                Some(Mode::Read),
                "-cmodel=x",
            ),
            (Codex, "--ask-for-approval untrusted", None, ""),
            (Codex, "--yolo", Some(Mode::Free), ""),
            (
                Antigravity,
                "--mode accept-edits --model x",
                Some(Mode::Edit),
                "--model x",
            ),
            (
                Antigravity,
                "--dangerously-skip-permissions",
                Some(Mode::Free),
                "",
            ),
        ] {
            let mut args = words(line);
            assert_eq!(Mode::of(kind, &args), mode, "{line}");
            without(kind, &mut args);
            assert_eq!(args, words(rest), "{line}");
        }
    }

    /// Regression: Codex refuses to fork a thread started with `--sandbox`, so side chats in
    /// every Vapor Codex session failed with "The server did not confirm the requested fork
    /// permissions or directories". The setting keeps the same sandbox and lets the fork through.
    #[test]
    fn vapor_names_codex_s_sandbox_without_the_option() {
        assert!(left_open(Codex, &[]));
        for mode in ALL {
            let args: Vec<_> = mode.args(Codex).iter().map(|s| s.to_string()).collect();
            assert!(!args.iter().any(|arg| arg.starts_with("-s")), "{args:?}");
            assert!(!args.iter().any(|arg| arg.starts_with("--sandbox")));
            // A later start that already has them keeps them as they are.
            assert_eq!(left_open(Codex, &args), mode == Mode::Free);
        }
    }

    #[test]
    fn codex_says_its_mode_in_every_form_of_its_record() {
        let restricted = |access: &str| {
            serde_json::json!({"type": "managed", "file_system": {"type": "restricted",
                "entries": [{"access": "read"}, {"access": access}]}})
        };
        for (row, mode) in [
            (
                serde_json::json!({"active_permission_profile": {"id": ":read-only"}}),
                Some(Mode::Read),
            ),
            (
                serde_json::json!({"sandbox_policy": {"type": "read-only"}}),
                Some(Mode::Read),
            ),
            (
                serde_json::json!({"permission_profile": restricted("read"),
                "active_permission_profile": {"id": "mine"}}),
                Some(Mode::Read),
            ),
            (
                serde_json::json!({"permission_profile": restricted("write"),
                "active_permission_profile": {"id": "mine"}}),
                None,
            ),
            (
                serde_json::json!({"permission_profile": restricted("write"),
                "approvals_reviewer": "user"}),
                Some(Mode::Edit),
            ),
            (
                serde_json::json!({"active_permission_profile": {"id": ":workspace"},
                "approvals_reviewer": "auto_review"}),
                Some(Mode::Auto),
            ),
            (
                serde_json::json!({"sandbox_policy": {"type": "workspace-write"},
                "collaboration_mode": {"mode": "plan"}}),
                Some(Mode::Plan),
            ),
            (
                serde_json::json!({"permission_profile": {"type": "disabled"}}),
                Some(Mode::Free),
            ),
            (serde_json::json!({"model": "gpt-6.3-astra"}), None),
        ] {
            assert_eq!(Mode::codex(&row), mode, "{row}");
        }
    }
}
