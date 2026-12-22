// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Who each client on this computer is signed in as, and how Vapor saves that login.
//!
//! Vapor asks the client's own commands. It never reads a stored password or token.

use crate::client::VaporClient;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use vapor_os::private_file;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, PoolSnapshot, ProviderKind};
use vapor_providers::{claude_auth, codex_rpc, host_identity, import};

/// A client answers in about a second. This only ends one that hangs.
const READ_WITHIN: Duration = Duration::from_secs(20);

pub(crate) const fn name(client: ProviderKind) -> &'static str {
    match client {
        ProviderKind::Claude => "Claude Code",
        ProviderKind::Codex => "Codex",
        ProviderKind::Antigravity => "Antigravity",
    }
}

/// The page that says how to install a client.
pub(crate) const fn install_page(client: ProviderKind) -> &'static str {
    match client {
        ProviderKind::Claude => "https://code.claude.com/docs/en/setup",
        ProviderKind::Codex => "https://developers.openai.com/codex/cli",
        ProviderKind::Antigravity => "https://antigravity.google/cli",
    }
}

/// The client's program. Nothing when it isn't installed.
pub(crate) fn program(client: ProviderKind, home: &Path) -> Option<PathBuf> {
    let (variable, name) = match client {
        ProviderKind::Claude => ("VAPOR_CLAUDE_BIN", "claude"),
        ProviderKind::Codex => ("VAPOR_CODEX_BIN", "codex"),
        ProviderKind::Antigravity => ("VAPOR_AGY_BIN", "agy"),
    };
    let named = std::env::var(variable).unwrap_or_default();
    let name = Some(named.trim()).filter(|n| !n.is_empty()).unwrap_or(name);
    let runs = |path: &PathBuf| {
        path.metadata().is_ok_and(|file| {
            file.is_file() && vapor_os::process::is_executable(&file) != Some(false)
        })
    };
    if Path::new(name).components().count() > 1 {
        return Some(PathBuf::from(name)).filter(runs);
    }
    // A pane that Rex opens can have a shorter `PATH` than the person's shell. The service's
    // own path names the folders that clients install to.
    let service = crate::daemon::default_launch_agent_path(home);
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain(std::env::split_paths(&service))
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(runs)
}

/// Where a client keeps one login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) client: ProviderKind,
    /// The folder the client is told to use, or nothing for the one it uses by itself. On a
    /// Mac, Claude Code stores a login under another name as soon as a folder is named, so
    /// naming its usual folder would hide the login that `claude` made.
    pub(crate) folder: Option<PathBuf>,
}

/// Who is signed in at a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    SignedIn(Account),
    SignedOut,
    /// The client failed, took too long, or named no address.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    pub(crate) email: String,
    /// Tells two accounts with one address apart, such as a personal plan and a team's.
    pub(crate) subject: Option<String>,
}

impl Account {
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.email.eq_ignore_ascii_case(&other.email)
            && match (&self.subject, &other.subject) {
                (Some(mine), Some(theirs)) => mine == theirs,
                _ => true,
            }
    }
}

impl Place {
    /// The place a client uses when nobody names a folder.
    pub(crate) fn own(client: ProviderKind, home: &Path) -> Self {
        let folder = match client {
            ProviderKind::Claude => claude_auth::inherited_profile(),
            ProviderKind::Codex => Some(
                std::env::var_os("CODEX_HOME")
                    .filter(|folder| !folder.is_empty())
                    .map_or_else(|| home.join(".codex"), PathBuf::from),
            ),
            ProviderKind::Antigravity => None,
        };
        Self { client, folder }
    }

    /// The place of a login that Vapor has.
    pub(crate) fn of(row: &AccountRecord, home: &Path) -> Self {
        let named = row.config_dir.as_deref().filter(|dir| !dir.is_empty());
        match (row.provider, named) {
            (ProviderKind::Claude | ProviderKind::Codex, Some(dir)) => Self {
                client: row.provider,
                folder: Some(dir.into()),
            },
            (ProviderKind::Codex, None) => Self::own(ProviderKind::Codex, home),
            (client, _) => Self {
                client,
                folder: None,
            },
        }
    }

    /// A private folder for one more login of `client`. The folder keeps its name: a rename
    /// would lose the login, because Claude Code stores it under a name made from the path.
    pub(crate) fn make(client: ProviderKind, home: &Path) -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("Vapor couldn't make a folder for the login: {e}");
        let parent = home
            .join(".config/vapor/profiles")
            .join(import::provider_id_prefix(client));
        private_file::create_dir(&parent, true).map_err(failed)?;
        for number in 1..1000 {
            let folder = parent.join(number.to_string());
            match private_file::create_dir(&folder, false) {
                Ok(()) => {
                    let place = Self {
                        client,
                        folder: Some(folder),
                    };
                    place.prepare().map_err(failed)?;
                    return Ok(place);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(failed(error)),
            }
        }
        Err("Vapor has 999 folders for this client. Remove one that no login uses.".into())
    }

    /// Codex can keep a login in the system's keychain, where the daemon can't see whether
    /// this folder has one. The setting applies to the sign-in and to every later session.
    fn prepare(&self) -> std::io::Result<()> {
        match (self.client, &self.folder) {
            (ProviderKind::Codex, Some(folder)) => {
                private_file::open(&folder.join("config.toml"), private_file::Create::New)?
                    .write_all(b"cli_auth_credentials_store = \"file\"\n")
            }
            _ => Ok(()),
        }
    }

    /// Where the login's files are, whether or not the client is told so.
    fn files(&self, home: &Path) -> PathBuf {
        self.folder.clone().unwrap_or_else(|| {
            home.join(match self.client {
                ProviderKind::Claude => ".claude",
                ProviderKind::Codex => ".codex",
                ProviderKind::Antigravity => ".gemini/antigravity-cli",
            })
        })
    }

    pub(crate) fn shares_files_with(&self, other: &Self, home: &Path) -> bool {
        let real = |place: &Self| {
            let files = place.files(home);
            files.canonicalize().unwrap_or(files)
        };
        self.client == other.client && real(self) == real(other)
    }

    /// Asks the client who is signed in here. This waits for the client, and Codex also asks
    /// its service, so never call it on the thread that draws.
    pub(crate) fn read(&self, program: &Path, home: &Path) -> Reading {
        let files = self.files(home);
        // A client that never ran has no login, and asking would make its first files.
        let started = files.is_dir()
            || (self.client == ProviderKind::Claude
                && self.folder.is_none()
                && home.join(".claude.json").is_file());
        if !started {
            return Reading::SignedOut;
        }
        let Some(program) = program.to_str() else {
            return Reading::Unknown;
        };
        let account = |email, subject| Reading::SignedIn(Account { email, subject });
        match self.client {
            ProviderKind::Claude => {
                let status =
                    claude_auth::status_for_profile(program, self.folder.as_deref(), READ_WITHIN);
                match claude_auth::status_login(status.as_ref()) {
                    claude_auth::StatusLogin::SignedIn(email) => {
                        let organization = status.as_ref().and_then(|s| s["orgId"].as_str());
                        account(email, organization.map(str::to_owned))
                    }
                    claude_auth::StatusLogin::SignedOut => Reading::SignedOut,
                    claude_auth::StatusLogin::Unknown => Reading::Unknown,
                }
            }
            ProviderKind::Codex => {
                match codex_rpc::onboarding_login(program, &files, true, READ_WITHIN) {
                    Ok(Some(login)) => account(login.email, login.identity),
                    Ok(None) => Reading::SignedOut,
                    Err(_) => Reading::Unknown,
                }
            }
            ProviderKind::Antigravity => match import::antigravity_email(program, READ_WITHIN) {
                Ok(Some(email)) => account(email, None),
                Ok(None) => Reading::SignedOut,
                Err(_) => Reading::Unknown,
            },
        }
    }
}

/// The logins of `client` that Vapor has on this computer.
pub(crate) fn rows(pool: PoolSnapshot, client: ProviderKind, home: &Path) -> Vec<AccountRecord> {
    let installation = host_identity::load_host_id(home);
    let hostname = host_identity::local_hostname();
    let mut rows = pool.accounts;
    rows.retain(|row| {
        row.provider == client
            && host_identity::local_enrollment(row, installation.as_ref(), &hostname)
    });
    rows
}

/// The address a saved login belongs to, as far as Vapor knows without asking the client.
pub(crate) fn address(row: &AccountRecord) -> Option<String> {
    vapor_proto::ExclusiveSlotMeta::email_for(row)
        .or_else(|| vapor_proto::login_address(&row.label).map(str::to_ascii_lowercase))
}

/// The record of a new login. Its address is its name.
pub(crate) fn record(place: &Place, account: &Account) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: import::default_harness_id(place.client, &account.email).unwrap_or_else(|| {
            AccountId(format!(
                "{}:login",
                import::provider_id_prefix(place.client)
            ))
        }),
        label: account.email.clone(),
        provider: place.client,
        host_id: None,
        pinned_host: None,
        config_dir: place
            .folder
            .as_ref()
            .map(|folder| folder.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: place.client != ProviderKind::Antigravity,
    }
}

/// Saves a new login. A lost answer can mean that it was saved, so this looks before it
/// reports a failure.
pub(crate) async fn add(
    client: &VaporClient,
    record: &AccountRecord,
) -> Result<AccountRecord, String> {
    let why = match client.add_harness(record).await {
        Ok(saved) => return Ok(saved),
        Err(why) => why,
    };
    let rows = client.snapshot().await.map(|pool| pool.accounts);
    rows.unwrap_or_default()
        .into_iter()
        .find(|row| {
            row.provider == record.provider
                && row.label == record.label
                && row.config_dir == record.config_dir
        })
        .ok_or_else(|| format!("Vapor couldn't save this login: {why}"))
}
