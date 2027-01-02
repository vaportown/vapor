// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Client discovery shared by sign-in, probes, and launch.
//!
//! Add names and ordering to `ProviderKind`, and describe the local install
//! here. The adapter builds arguments without starting a session. Only
//! [`SessionProgram::prepare`] may spend time on final sign-in checks before
//! the wrapper reports a start. A client can publish its model list with a
//! usage reading through [`crate::model_cache::ObservedCatalog`].

use std::path::{Path, PathBuf};
use vapor_proto::{AccountRecord, ProviderKind};

/// How to find the installed client and its default profile. Keep the program,
/// login, and launch paths in agreement. [usage.actions]
pub struct Installation {
    pub instructions: &'static str,
    pub binary_env: &'static str,
    /// The shell's profile selector. A shared sign-in has no selector.
    pub profile_env: Option<&'static str>,
    pub folder: &'static str,
}

/// Resolve an explicit installation consistently in setup, model discovery,
/// probes, and session launch. Ignore empty overrides.
pub fn program(kind: ProviderKind) -> String {
    program_with(kind, |name| std::env::var(name).ok())
}

fn program_with(kind: ProviderKind, lookup: impl Fn(&str) -> Option<String>) -> String {
    let primary = installation(kind).binary_env;
    let legacy = (kind == ProviderKind::Antigravity).then_some("OH_AGY_BIN");
    std::iter::once(primary)
        .chain(legacy)
        .filter_map(lookup)
        .find_map(|s| (!s.trim().is_empty()).then(|| s.trim().to_owned()))
        .unwrap_or_else(|| kind.command().to_owned())
}

pub const fn installation(kind: ProviderKind) -> Installation {
    match kind {
        ProviderKind::Claude => Installation {
            instructions: "https://code.claude.com/docs/en/setup",
            binary_env: "VAPOR_CLAUDE_BIN",
            profile_env: Some(crate::claude_auth::FOLDER),
            folder: ".claude",
        },
        ProviderKind::Codex => Installation {
            instructions: "https://developers.openai.com/codex/cli",
            binary_env: "VAPOR_CODEX_BIN",
            profile_env: Some("CODEX_HOME"),
            folder: ".codex",
        },
        ProviderKind::Antigravity => Installation {
            instructions: "https://antigravity.google/cli",
            binary_env: "VAPOR_AGY_BIN",
            profile_env: None,
            folder: ".gemini/antigravity-cli",
        },
        ProviderKind::Grok => Installation {
            instructions: "https://docs.grok.com/build/whats-new",
            binary_env: "VAPOR_GROK_BIN",
            profile_env: Some(crate::grok::FOLDER),
            folder: ".grok",
        },
    }
}

/// The same folders that Vapor gives the service when it starts without
/// the person's shell. Rex can also start a pane with a shorter PATH.
pub fn service_path(home: &Path) -> String {
    let system = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";
    let bin = home.join(".local/bin");
    match bin.to_str() {
        Some(local) if bin.is_absolute() && !local.contains(':') => format!("{local}:{system}"),
        _ => system.to_owned(),
    }
}

pub fn installed_program(kind: ProviderKind, home: &Path) -> Option<PathBuf> {
    locate(&program(kind), Some(home))
}

/// Callers checking what a bare command in this shell means must use PATH alone.
pub(crate) fn executable(name: &str) -> Option<PathBuf> {
    locate(name, None)
}

/// Retain the executable name (some clients choose their interface from it)
/// and never search the current project's relative PATH entries.
pub(crate) fn locate(name: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = Path::new(name);
    let usable = |p: &Path| {
        p.is_absolute()
            && p.metadata()
                .is_ok_and(|m| m.is_file() && vapor_os::process::is_executable(&m) == Some(true))
    };
    if path.is_absolute() {
        return usable(path).then(|| path.to_owned());
    }
    if path.file_name()? != path.as_os_str() {
        return None;
    }
    let search = std::env::var_os("PATH").unwrap_or_default();
    let service = home.map(service_path).unwrap_or_default();
    std::env::split_paths(&search)
        .chain(std::env::split_paths(&service))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| usable(p))
}

/// Only a verified mismatch before the client starts can move a fresh
/// request to another login. Keep billing, identity, and spawn failures final.
#[derive(Debug)]
pub enum LaunchError {
    NotOffered(String),
    Stop(String),
}

impl LaunchError {
    pub fn message(self) -> String {
        match self {
            Self::NotOffered(why) | Self::Stop(why) => why,
        }
    }
}

impl From<String> for LaunchError {
    fn from(why: String) -> Self {
        Self::Stop(why)
    }
}

/// The program checked for one launch, together with the inherited settings
/// to remove before applying its login. [sessions.by-hand]
pub struct SessionProgram {
    pub path: PathBuf,
    pub remove_env: &'static [&'static str],
}

impl SessionProgram {
    /// Do this only for a session about to start, never while previewing a
    /// command, selecting a model, or restoring the previous screen.
    pub fn prepare(
        account: &AccountRecord,
        spec: &mut vapor_core::SpawnSpec,
    ) -> Result<Self, String> {
        Self::prepare_with_effort(account, spec, None).map_err(LaunchError::message)
    }

    /// A family preference can be fitted to a live offer. A level written
    /// on the command line always takes precedence. [prompt.newest]
    pub fn prepare_with_effort(
        account: &AccountRecord,
        spec: &mut vapor_core::SpawnSpec,
        preferred: Option<vapor_proto::home::Effort>,
    ) -> Result<Self, LaunchError> {
        let mut path = PathBuf::from(&spec.program);
        let remove_env: &'static [&'static str] = match account.provider {
            // The parent shell or session can name a different login.
            ProviderKind::Claude => &[crate::claude_auth::FOLDER],
            ProviderKind::Codex => &[],
            ProviderKind::Antigravity if account.has_agy_profile() => crate::agy_profile::REMOVE,
            ProviderKind::Antigravity => &[],
            ProviderKind::Grok => {
                path = crate::grok::verified_program(&spec.program)?;
                crate::grok::prepare(&path, account, &mut spec.argv, preferred)?;
                crate::grok::REMOVE_ENV
            }
        };
        Ok(Self { path, remove_env })
    }
}

/// A wrapped client's environment names its own login. Treat that as a
/// session detail, never as the person's choice for a nested session.
pub fn inherited_profile(kind: ProviderKind) -> Option<PathBuf> {
    profile_with(kind, |name| std::env::var_os(name))
}

fn profile_with(
    kind: ProviderKind,
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if lookup("VAPOR_ACCOUNT_ID").is_some() {
        return None;
    }
    let path = PathBuf::from(lookup(installation(kind).profile_env?)?);
    (!path.as_os_str().is_empty() && (kind != ProviderKind::Grok || path.is_absolute()))
        .then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use vapor_proto::home::Client;

    #[test]
    fn a_profile_cannot_add_another_directory_to_the_service_path() {
        assert!(service_path(Path::new("/home/dev")).starts_with("/home/dev/.local/bin:"));
        for home in ["relative", "/home/dev:/other"] {
            let path = service_path(Path::new(home));
            assert!(!path.contains(".local/bin"));
            assert!(std::env::split_paths(&path).all(|p| p.is_absolute()));
        }
    }

    #[test]
    fn antigravity_uses_the_old_override_only_without_the_new_one() {
        let binary = |new: &str| {
            program_with(ProviderKind::Antigravity, |key| match key {
                "VAPOR_AGY_BIN" => Some(new.into()),
                "OH_AGY_BIN" => Some("/opt/bin/oh-agy".into()),
                _ => None,
            })
        };
        assert_eq!(binary("/opt/bin/vapor-agy"), "/opt/bin/vapor-agy");
        assert_eq!(binary(""), "/opt/bin/oh-agy");
    }

    // [usage.actions] Each login the person can add must be usable by the
    // command they type, the daemon, and a client selected in Home.
    #[test]
    fn every_subscription_has_one_program_and_one_setup_choice() {
        let choices: BTreeSet<_> = Client::subscriptions()
            .map(|(c, k)| {
                assert_eq!(Client::subscription(k), c);
                k
            })
            .collect();
        assert_eq!(choices, ProviderKind::ALL.into());
        let mut variables = BTreeSet::new();
        for kind in ProviderKind::ALL {
            let info = installation(kind);
            assert_eq!(crate::adapter_for(kind).kind(), kind);
            assert_eq!(ProviderKind::from_command(kind.command()), Some(kind));
            assert_eq!(ProviderKind::from_command(kind.as_str()), Some(kind));
            assert_eq!(ProviderKind::parse_str(kind.as_str()), Some(kind));
            if kind.as_str() != kind.command() {
                assert!(ProviderKind::parse_str(kind.command()).is_none());
            }
            assert!(variables.insert(info.binary_env));
            assert_eq!(program_with(kind, |_| None), kind.command());
            assert_eq!(program_with(kind, |_| Some(" ".into())), kind.command());
            assert_eq!(
                program_with(kind, |var| (var == info.binary_env)
                    .then(|| "custom".into())),
                "custom"
            );
            if let Some(var) = info.profile_env {
                assert!(variables.insert(var));
                assert_eq!(
                    profile_with(kind, |key| (key == var)
                        .then(|| std::env::temp_dir().into_os_string())),
                    Some(std::env::temp_dir())
                );
                assert!(
                    profile_with(kind, |_| Some(std::env::temp_dir().into_os_string())).is_none()
                );
            }
        }
    }
}
