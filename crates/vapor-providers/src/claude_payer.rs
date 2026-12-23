// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The login pays for a Claude Code session. A key in the shell doesn't.
//!
//! Claude Code prefers a key or a token in its environment to the login in its folder. Vapor
//! leaves them out, and the commands that the agent runs get them back: Claude Code reads
//! `CLAUDE_ENV_FILE` before each command.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Each of these pays or signs in in place of the login.
const KEYS: [&str; 5] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "ANTHROPIC_PROFILE",
];

/// With one of these the person chose another service, which needs the key.
const SERVICES: [&str; 7] = [
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_VERTEX",
];

/// It can hold a key, too.
const HEADERS: &str = "ANTHROPIC_CUSTOM_HEADERS";

/// The script that Claude Code reads before each command of the agent.
const FILE: &str = "CLAUDE_ENV_FILE";

/// Comes before the name of a variable that only the agent's commands get.
const KEPT: &str = "VAPOR_KEPT_";

pub const NOTICE: &str =
    "A key or token in your shell doesn't pay for this session. Its login does.";

/// The variables with which Claude Code signs in as somebody else, or asks another service.
pub fn account_variables() -> impl Iterator<Item = &'static str> {
    KEYS.into_iter().chain(SERVICES).chain([HEADERS])
}

/// The variables that `claude` starts without, where `var` reads the shell's.
pub fn left_out(var: impl Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    let own = |value: &OsString| value.to_string_lossy().contains("//api.anthropic.com");
    if SERVICES
        .iter()
        .any(|name| set(name).is_some_and(|value| !own(&value)))
    {
        return Vec::new();
    }
    let keys = KEYS.into_iter();
    keys.filter_map(|name| Some((name, set(name)?))).collect()
}

/// Whether the login pays although `name` is set.
pub fn is_left_out(name: &str) -> bool {
    left_out(|name| std::env::var_os(name))
        .iter()
        .any(|(key, _)| *key == name)
}

/// The variables that take the place of the ones left out. They hold no more than the shell
/// did, and the script in `state` names them without their values.
pub fn for_commands(
    left_out: &[(&'static str, OsString)],
    file: Option<OsString>,
    state: &Path,
) -> io::Result<Vec<(String, OsString)>> {
    let script = script_in(state)?;
    let own = file.filter(|file| !file.is_empty() && Path::new(file) != script);
    let kept = left_out.iter().map(|(name, value)| (*name, value.clone()));
    let kept = kept.chain(own.map(|own| (FILE, own)));
    let mut vars: Vec<_> = kept
        .map(|(name, value)| (format!("{KEPT}{name}"), value))
        .collect();
    vars.push((FILE.into(), script.into()));
    Ok(vars)
}

fn script_in(state: &Path) -> io::Result<PathBuf> {
    let mut text = String::from(
        "# Vapor starts Claude Code without these, so your login pays for the session.\n\
         # The agent's commands get them as your shell has them.\n",
    );
    for name in KEYS {
        text.push_str(&format!(
            "[ -z \"${{{KEPT}{name}-}}\" ] || {{ export {name}=\"${KEPT}{name}\"; unset {KEPT}{name}; }}\n"
        ));
    }
    text.push_str(&format!(
        "[ -z \"${{{KEPT}{FILE}-}}\" ] || . \"${KEPT}{FILE}\"\n"
    ));
    let path = state.join("claude-commands.sh");
    if std::fs::read_to_string(&path).is_ok_and(|was| was == text) {
        return Ok(path);
    }
    vapor_os::private_file::create_dir(state, true)?;
    crate::stage::stage_atomic_with(&path, |file| file.write_all(text.as_bytes()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_left_out_unless_the_person_chose_another_service() {
        let left = |set: &[(&str, &str)]| {
            let var = |name: &str| {
                let own = set.iter().find(|(own, _)| *own == name);
                own.map(|(_, value)| OsString::from(value))
            };
            let left = left_out(var).into_iter();
            left.map(|(name, _)| name).collect::<Vec<_>>()
        };
        let key = ("ANTHROPIC_API_KEY", "made-up");
        let token = ("ANTHROPIC_AUTH_TOKEN", "made-up");
        assert_eq!(left(&[key, token]), [key.0, token.0]);
        assert!(left(&[(key.0, ""), ("HOME", "/work")]).is_empty());
        assert_eq!(
            left(&[key, ("ANTHROPIC_BASE_URL", "https://api.anthropic.com")]),
            [key.0]
        );
        for service in [
            ("ANTHROPIC_BASE_URL", "https://gateway.example"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
        ] {
            assert!(left(&[key, service]).is_empty(), "{service:?}");
        }
    }
}
