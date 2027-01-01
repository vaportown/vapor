// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Who each client on this computer is signed in as, and how Vapor saves that login.
//!
//! Vapor asks the client's own commands. It never reads a stored password or token.

use crate::client::{RegistrationError, VaporClient};
use std::io::Write;
use std::path::{Path, PathBuf};
use vapor_core::ranking::{only_by_name, timed_hold};
use vapor_os::private_file;
use vapor_proto::home::Client;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ExclusiveSlotMeta, ExclusiveSlotState,
    PoolSnapshot, ProviderKind,
};
use vapor_providers::{
    LOGIN_STATUS_TIMEOUT, claude, claude_auth, codex_rpc, host_identity, import, sharing,
};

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
    /// The folder with the login's files. Nothing for the shared Antigravity login, and
    /// for a Claude login that Vapor 0.7 saved without its folder.
    pub(crate) folder: Option<PathBuf>,
}

fn profiles(client: ProviderKind, home: &Path) -> PathBuf {
    home.join(".config/vapor/profiles")
        .join(import::provider_id_prefix(client))
}

/// Only a successful `Place::make` gives the caller the right to discard a login.
/// Keep the directory open so a replacement cannot reuse its inode.
pub(crate) struct Made {
    place: Place,
    directory: std::fs::File,
}

impl Made {
    pub(crate) fn place(&self) -> &Place {
        &self.place
    }

    pub(crate) fn current_folder(&self, home: &Path) -> Option<&Path> {
        let mut folder = self.place.folder.as_deref()?;
        if self.place.client == ProviderKind::Antigravity {
            // The record names the data folder. The handle pins the private home.
            let name = vapor_providers::agy_profile::folder(folder).ok()?;
            if vapor_providers::agy_profile::resolve(home, name).ok()? != folder {
                return None;
            }
            folder = folder.ancestors().nth(2)?;
        }
        let parent = profiles(self.place.client, &home.canonicalize().ok()?);
        if folder.parent()?.canonicalize().ok()? != parent {
            return None;
        }
        let original = private_file::directory_identity(&self.directory.metadata().ok()?)?;
        let current = private_file::directory_identity(&folder.symlink_metadata().ok()?)?;
        (current == original).then_some(folder)
    }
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

/// A shell override can help find a login, but it doesn't say where Vapor saved it.
pub(crate) fn saved_folder(row: &AccountRecord) -> Option<&str> {
    row.config_dir.as_deref().filter(|dir| !dir.is_empty())
}

impl Place {
    /// The place a client uses when nobody names a folder.
    pub(crate) fn own(client: ProviderKind, home: &Path) -> Self {
        let folder = match client {
            ProviderKind::Claude => {
                Some(claude_auth::inherited_profile().unwrap_or_else(|| home.join(".claude")))
            }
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
        match (row.provider, saved_folder(row)) {
            (ProviderKind::Claude | ProviderKind::Codex, Some(dir)) => Self {
                client: row.provider,
                folder: Some(dir.into()),
            },
            (ProviderKind::Codex, None) => Self::own(ProviderKind::Codex, home),
            (ProviderKind::Claude, None) => Self {
                client: row.provider,
                folder: claude::login_folder(row),
            },
            (client, _) => Self {
                client,
                folder: None,
            },
        }
    }

    /// A private folder for one more login of `client`. The folder keeps its name: a rename
    /// would lose the login, because Claude Code stores it under a name made from the path.
    pub(crate) fn make(
        client: ProviderKind,
        home: &Path,
        rows: &[AccountRecord],
    ) -> Result<Made, String> {
        let failed = |e: std::io::Error| format!("Vapor couldn't make a folder for the login: {e}");
        if client == ProviderKind::Antigravity {
            let config = vapor_providers::agy_profile::create(home).map_err(failed)?;
            let root = config
                .ancestors()
                .nth(2)
                .ok_or("Check the private Antigravity folder.")?;
            let directory = std::fs::File::open(root).map_err(failed)?;
            let place = Self {
                client,
                folder: Some(config),
            };
            return Ok(Made { place, directory });
        }
        let parent = profiles(client, home);
        private_file::create_dir(&parent, true).map_err(failed)?;
        // A missing folder can still name an existing login in the keychain.
        // Compare the parent since the folder itself may no longer resolve.
        let reserved: std::collections::HashSet<_> = rows
            .iter()
            .filter(|row| row.provider == client)
            .filter_map(saved_folder)
            .map(Path::new)
            .filter(|path| {
                path.parent()
                    .is_some_and(|dir| claude_auth::same_folder(dir, &parent))
            })
            .filter_map(Path::file_name)
            .collect();
        for number in 1..1000 {
            let name = number.to_string();
            if reserved.contains(std::ffi::OsStr::new(&name)) {
                continue;
            }
            let folder = parent.join(name);
            match private_file::create_dir(&folder, false) {
                Ok(()) => {
                    let directory = std::fs::File::open(&folder).map_err(failed)?;
                    let place = Self {
                        client,
                        folder: Some(folder),
                    };
                    place.prepare().map_err(failed)?;
                    return Ok(Made { place, directory });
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

    /// Where the login's files are, also when Vapor didn't save that.
    pub(crate) fn files(&self, home: &Path) -> PathBuf {
        self.folder.clone().unwrap_or_else(|| {
            home.join(match self.client {
                ProviderKind::Claude => ".claude",
                ProviderKind::Codex => ".codex",
                ProviderKind::Antigravity => ".gemini/antigravity-cli",
            })
        })
    }

    pub(crate) fn shares_files_with(&self, other: &Self, home: &Path) -> bool {
        self.client == other.client
            && claude_auth::same_folder(&self.files(home), &other.files(home))
    }

    pub(crate) fn row_in<'a>(
        &self,
        rows: &'a [AccountRecord],
        home: &Path,
    ) -> Option<&'a AccountRecord> {
        rows.iter()
            .find(|row| self.shares_files_with(&Self::of(row, home), home))
    }

    /// Asks the client who is signed in here. This waits for the client, so never call it on
    /// the thread that draws. With `subject`, Codex also asks its service.
    pub(crate) fn read(&self, program: &Path, home: &Path, subject: bool) -> Reading {
        let files = self.files(home);
        // A client that never ran has no login, and asking would make its first files.
        let started = files.is_dir()
            || (self.client == ProviderKind::Claude
                && claude_auth::same_folder(&files, &home.join(".claude"))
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
                let status = claude_auth::status_for_profile(
                    program,
                    self.folder.as_deref(),
                    LOGIN_STATUS_TIMEOUT,
                );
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
                match codex_rpc::onboarding_login(program, &files, subject, LOGIN_STATUS_TIMEOUT) {
                    Ok(Some(login)) => account(login.email, login.identity),
                    Ok(None) => Reading::SignedOut,
                    Err(_) => Reading::Unknown,
                }
            }
            ProviderKind::Antigravity => {
                match import::antigravity_email(program, LOGIN_STATUS_TIMEOUT) {
                    Ok(Some(email)) => account(email, None),
                    Ok(None) => Reading::SignedOut,
                    Err(_) => Reading::Unknown,
                }
            }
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

pub(crate) fn shell_profile(client: Client) -> Option<(ProviderKind, PathBuf)> {
    Some(match client {
        Client::Claude => (ProviderKind::Claude, claude_auth::inherited_profile()?),
        // In a session that Vapor started, the variable names the folder of its login.
        Client::Codex if std::env::var_os("VAPOR_ACCOUNT_ID").is_none() => {
            let folder = std::env::var_os("CODEX_HOME").filter(|folder| !folder.is_empty())?;
            (ProviderKind::Codex, PathBuf::from(folder))
        }
        _ => return None,
    })
}

/// The login whose folder the person's shell names, as in
/// `CLAUDE_CONFIG_DIR=~/.claude-work vapor claude`, if no session goes there by itself: a separate
/// one, or one that can be billed per token. Among the others Vapor picks, whatever the shell
/// names.
pub(crate) async fn named_in_shell(vapor: &VaporClient, client: Client) -> Option<AccountId> {
    let (client, folder) = shell_profile(client)?;
    let home = vapor_os::paths::local_client_home()?;
    let logins = rows(vapor.snapshot().await.ok()?, client, &home);
    let is_named = |login: &&AccountRecord| {
        let own = sharing::folder(login, &home);
        let own = own.filter(|_| login.is_separate() || only_by_name(login, &logins));
        own.is_some_and(|own| claude_auth::same_folder(&own, &folder))
    };
    logins.iter().find(is_named).map(|login| login.id.clone())
}

/// The address a saved login belongs to, as far as Vapor knows without asking the client.
pub(crate) fn address(row: &AccountRecord) -> Option<String> {
    ExclusiveSlotMeta::email_for(row)
        .or_else(|| claude_auth::address_in_name(&row.label).map(str::to_ascii_lowercase))
}

/// The saved reason for a pause from an earlier release.
pub(crate) fn hold(readiness: &AccountReadiness) -> Option<&str> {
    match readiness {
        AccountReadiness::Held { reason } => Some(reason),
        AccountReadiness::Limited { reason, .. } if timed_hold(readiness) => {
            let why = reason.split_once(": ").map(|(_, why)| why);
            Some(why.unwrap_or(reason))
        }
        _ => None,
    }
}

/// Vapor records sign-in problems as signed out or as a provider restriction without
/// a reset. A person's hold is Held or has a deadline, regardless of the reason.
pub(crate) fn needed_sign_in(readiness: &AccountReadiness) -> bool {
    match readiness {
        AccountReadiness::SignedOut => true,
        AccountReadiness::Limited {
            resets_at_secs: None,
            reason,
        } => reason == claude_auth::UNVERIFIED || reason == "Local login unavailable",
        _ => false,
    }
}

/// A login in the folder that the person's shell names for Claude Code.
pub(crate) enum Shell {
    /// Vapor 0.7 saved it without its folder. This is the record with the folder.
    Known(AccountRecord),
    New(AccountRecord),
}

/// Saves the login in the folder that the person's shell names for Claude Code, and returns
/// what changed. Only a command that the person runs can do this, because the daemon doesn't
/// see their shell.
pub(crate) async fn save_shell_folder(
    client: &VaporClient,
    home: &Path,
) -> Result<Option<AccountRecord>, String> {
    match shell_login(client, home).await? {
        Some(Shell::Known(row)) => {
            client.upsert_account(&row).await?;
            Ok(Some(row))
        }
        Some(Shell::New(row)) => add(client, &row, home).await.map(Some),
        None => Ok(None),
    }
}

/// The login that [`save_shell_folder`] has to save.
pub(crate) async fn shell_login(
    client: &VaporClient,
    home: &Path,
) -> Result<Option<Shell>, String> {
    let (Some(folder), Some(program)) = (
        claude_auth::inherited_profile(),
        program(ProviderKind::Claude, home),
    ) else {
        return Ok(None);
    };
    let place = Place {
        client: ProviderKind::Claude,
        folder: Some(folder),
    };
    let mut rows = rows(client.snapshot().await?, ProviderKind::Claude, home);
    if rows.iter().any(|row| {
        saved_folder(row).is_some() && Place::of(row, home).shares_files_with(&place, home)
    }) {
        return Ok(None);
    }
    let (asked, at) = (place.clone(), home.to_owned());
    let reading = tokio::task::spawn_blocking(move || asked.read(&program, &at, false)).await;
    let Ok(Reading::SignedIn(account)) = reading else {
        return Ok(None);
    };
    // Vapor 0.7 saved no folder for this login, and its sessions used the shell's.
    let theirs = |row: &AccountRecord| {
        saved_folder(row).is_none()
            && address(row).is_none_or(|address| address.eq_ignore_ascii_case(&account.email))
    };
    let new = record(&place, &account);
    Ok(Some(match rows.iter().position(theirs) {
        Some(index) => {
            let mut row = rows.swap_remove(index);
            row.config_dir = new.config_dir;
            Shell::Known(row)
        }
        None => Shell::New(new),
    }))
}

/// The record of a new login. Its address is its name.
pub(crate) fn record(place: &Place, account: &Account) -> AccountRecord {
    let mut row = AccountRecord {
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
    };
    if place.client == ProviderKind::Antigravity {
        // Somebody is signed in to it, so this is the login that Antigravity uses.
        ExclusiveSlotMeta {
            state: ExclusiveSlotState::Active,
            email: Some(account.email.to_ascii_lowercase()),
            browser_profile: None,
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut row);
    }
    row
}

/// A lost answer can mean the daemon saved the login. An explicit refusal is final,
/// even if an older daemon still shows the login in memory.
pub(crate) async fn add(
    client: &VaporClient,
    record: &AccountRecord,
    home: &Path,
) -> Result<AccountRecord, String> {
    let explain = |why: String| format!("Vapor couldn't save this login. {why}");
    let failure = match client.add_harness(record).await {
        Ok(saved) => return Ok(saved),
        Err(RegistrationError::Failed(why)) => return Err(explain(why)),
        Err(RegistrationError::Unconfirmed(why)) => explain(why),
    };
    let pool = client.snapshot().await.map_err(|_| failure.clone())?;
    rows(pool, record.provider, home)
        .into_iter()
        .find(|row| match (saved_folder(record), saved_folder(row)) {
            // The daemon may have returned an existing login with a different label.
            (Some(ours), Some(theirs)) => {
                claude_auth::same_folder(Path::new(ours), Path::new(theirs))
            }
            (None, None) => row.label == record.label,
            _ => false,
        })
        .ok_or(failure)
}

#[test]
fn only_a_lost_reply_can_confirm_a_login_from_the_pool() {
    use super::stand_in::{alone, serve};
    alone(|home| async move {
        home.daemon_runs();
        let login = record(
            &Place::own(ProviderKind::Claude, &home.0),
            &Account {
                email: "ann@example.com".into(),
                subject: None,
            },
        );
        let daemon = |refusal: Option<u16>| {
            let home = home.clone();
            let address = serve(move |asked| {
                if asked.what == "POST /v1/accounts/new" {
                    home.note("add login");
                    // An older daemon could show the new row even after a failed write.
                    let mut row: AccountRecord = serde_json::from_slice(&asked.body).unwrap();
                    row.label = "Work".into();
                    home.store().upsert_account(row).unwrap();
                    if let Some(status) = refusal {
                        asked.answer(status, "No space left on device");
                    }
                } else {
                    home.answer(asked);
                }
            });
            VaporClient::new(&format!("http://{address}"), None).unwrap()
        };
        for (status, reason) in [
            (500, "No space left on device"),
            (404, "vapor daemon restart"),
            (405, "vapor daemon restart"),
        ] {
            let why = add(&daemon(Some(status)), &login, &home.0)
                .await
                .unwrap_err();
            assert!(why.contains(reason), "{why}");
            home.store().remove_account(&login.id, false).unwrap();
        }
        let saved = add(&daemon(None), &login, &home.0).await.unwrap();
        assert_eq!(saved.id, login.id);
        assert_eq!(saved.label, "Work");
        assert_eq!(home.calls("add login"), 4);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onboarding::stand_in::alone_in_shell;
    use vapor_proto::Sharing;

    #[test]
    fn a_shell_that_names_the_folder_of_a_separate_login_means_that_login() {
        let shell = [("CLAUDE_CONFIG_DIR", "work"), ("CODEX_HOME", "team")];
        alone_in_shell(&shell, |home| async move {
            let vapor = VaporClient::new("http://127.0.0.1:1", Some(home.store())).unwrap();
            for (client, provider, folder) in [
                (Client::Claude, ProviderKind::Claude, "work"),
                (Client::Codex, ProviderKind::Codex, "team"),
            ] {
                let place = home.0.join(folder);
                std::fs::create_dir(&place).unwrap();
                let named = async || named_in_shell(&vapor, client).await;
                assert_eq!(named().await, None, "Vapor has no such login");

                let mut login: AccountRecord = serde_json::from_value(serde_json::json!({
                    "id": folder, "provider": provider, "label": folder, "config_dir": place,
                    "readiness": "ready", "supports_images": true,
                    "active_sessions": 0, "active_frontier_sessions": 0,
                }))
                .unwrap();
                home.store().upsert_account(login.clone()).unwrap();
                assert_eq!(named().await, None, "Vapor picks among the shared ones");

                home.store().remove_account(&login.id, false).unwrap();
                login.set_sharing(Sharing::Separate);
                home.store().upsert_account(login.clone()).unwrap();
                assert_eq!(named().await, Some(login.id));
            }
            assert_eq!(named_in_shell(&vapor, Client::Antigravity).await, None);
        });
    }

    /// No session starts there by itself while the client has another login.
    #[test]
    fn a_shell_that_names_the_folder_of_a_login_billed_per_token_means_that_login() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
        let shell = [("CLAUDE_CONFIG_DIR", "paid"), ("CODEX_HOME", "team")];
        alone_in_shell(&shell, |home| async move {
            let vapor = VaporClient::new("http://127.0.0.1:1", Some(home.store())).unwrap();
            let add = |client: ProviderKind, id: &str, limits: Option<UsageSnapshot>| {
                let place = home.0.join(id);
                std::fs::create_dir(&place).unwrap();
                let login = serde_json::json!({
                    "id": id, "provider": client, "label": id, "config_dir": place,
                    "readiness": "ready", "usage": limits, "supports_images": true,
                    "active_sessions": 0, "active_frontier_sessions": 0,
                });
                let login = serde_json::from_value(login).unwrap();
                home.store().upsert_account(login).unwrap();
            };
            let bare = UsageSnapshot::default();
            let mut week = bare.clone();
            week.weekly = Some(QuotaWindow {
                used: BasisPoints::ZERO,
                resets_at_secs: None,
                window_secs: 604_800,
            });
            // Claude Code gives no reading for such a login, and Codex one without limits.
            for (client, provider, paid, limits, plan) in [
                (Client::Claude, ProviderKind::Claude, "paid", None, "max"),
                (
                    Client::Codex,
                    ProviderKind::Codex,
                    "team",
                    Some(bare),
                    "plus",
                ),
            ] {
                let named = async || named_in_shell(&vapor, client).await;
                add(provider, paid, limits);
                assert_eq!(named().await, None, "every session starts there");
                add(provider, plan, Some(week.clone()));
                assert_eq!(named().await, Some(AccountId(paid.into())));
            }
        });
    }
}
