// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Observe the native CLI's view of a local Claude profile. Its credential store
//! may be the OS keychain. A key or token in the environment is no login, and no
//! session runs on one ([`crate::claude_payer`]).
use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use vapor_core::PoolLedger;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};

pub const UNVERIFIED: &str = "Claude sign-in unverified";

/// Names the folder of a login to `claude`.
const FOLDER: &str = "CLAUDE_CONFIG_DIR";

/// Claude Code's settings, which also name the account.
const SETTINGS: &str = ".claude.json";

/// `claude auth status` answers in about a second.
const ASK_WITHIN: Duration = Duration::from_secs(3);

/// Who is signed in to `profile`, as the client says it.
pub fn status(bin: &str, profile: &Path, timeout: Duration) -> Option<Value> {
    let bin = OsStr::new(bin);
    let Some(own) = Own::of(profile) else {
        return ask(bin, Some(profile), Some(profile), timeout);
    };
    if let Some((named, true)) = own.last() {
        let answer = own.ask(bin, named, timeout);
        if status_login(answer.as_ref()) != StatusLogin::SignedOut {
            return answer;
        }
    }
    own.find(bin, timeout).1
}

/// Like [`status`]. Without a folder this asks about the login that `claude` finds by itself.
pub fn status_for_profile(bin: &str, profile: Option<&Path>, timeout: Duration) -> Option<Value> {
    match profile {
        Some(profile) => status(bin, profile, timeout),
        None => ask(OsStr::new(bin), None, None, timeout),
    }
}

/// Makes `command`, which starts `claude`, use the login in `folder`.
pub fn use_folder(command: &mut Command, bin: impl AsRef<OsStr>, folder: &Path) {
    match folder_to_name(bin, folder) {
        Some(name) => command.env(FOLDER, name),
        None => command.env_remove(FOLDER),
    };
}

/// The folder to name to `claude` for the login in `folder`. Nothing means that `claude` must
/// find the folder by itself.
pub fn folder_to_name(bin: impl AsRef<OsStr>, folder: &Path) -> Option<PathBuf> {
    let Some(own) = Own::of(folder) else {
        return Some(folder.to_owned());
    };
    let named = match own.last() {
        Some((named, true)) => named,
        _ => own.find(bin.as_ref(), ASK_WITHIN).0,
    };
    named.then_some(own.folder)
}

/// Call this after a sign-in to `folder`: the login can be at its other place now.
pub fn ask_again(folder: &Path) {
    if let Some(own) = Own::of(folder)
        && let Some((named, true)) = own.last()
    {
        own.note(named, false);
    }
}

/// The file with Claude Code's settings for `folder`. This never waits for the client.
pub fn settings_file(folder: &Path) -> PathBuf {
    match Own::of(folder) {
        Some(own) if !own.last().is_some_and(|(named, _)| named) => own.home.join(SETTINGS),
        _ => folder.join(SETTINGS),
    }
}

/// The folder of a login that Vapor saved without one. That is `~/.claude` when Claude Code's
/// settings there name the address that the login is called.
///
/// Without that proof the folder stays unknown. Vapor 0.7 saved no folder for `vapor harness
/// add` without `--config-dir`, also when the shell's `CLAUDE_CONFIG_DIR` named another one,
/// and then its sessions used the shell's.
pub fn unsaved_folder(row: &AccountRecord, home: &Path) -> Option<PathBuf> {
    let address = address_in_name(&row.label)?;
    default_addresses(home)
        .any(|email| email.eq_ignore_ascii_case(address))
        .then(|| home.join(".claude"))
}

fn default_addresses(home: &Path) -> impl Iterator<Item = String> {
    [home.join(SETTINGS), home.join(".claude").join(SETTINGS)]
        .into_iter()
        .filter_map(|file| crate::claude::email_in(&file))
}

/// A new registration can name the folder the client uses now. When both
/// macOS logins have settings, neither one's address can stand for the other.
pub fn folder_for_address(address: &str, home: &Path) -> Option<PathBuf> {
    let folder = inherited_profile().unwrap_or_else(|| home.join(".claude"));
    folder_address(&folder, home)?
        .eq_ignore_ascii_case(address.trim())
        .then_some(folder)
}

/// Recheck the command's suggestion on the host that saves the login.
pub(crate) fn folder_address(folder: &Path, home: &Path) -> Option<String> {
    if !folder.is_absolute() {
        return None;
    }
    if same_folder(folder, &home.join(".claude")) {
        let mut addresses = default_addresses(home);
        let first = addresses.next()?;
        if addresses.any(|other| !other.eq_ignore_ascii_case(&first)) {
            return None;
        }
        Some(first)
    } else {
        crate::claude::email_in(&folder.join(SETTINGS))
    }
}

/// The address that a login is called. Vapor 0.7 could write `you@example.com (local)`.
pub fn address_in_name(name: &str) -> Option<&str> {
    let name = name.trim();
    vapor_proto::login_address(name.strip_suffix(" (local)").unwrap_or(name))
}

/// Whether two paths lead to one folder, also through a link.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn ask(
    bin: &OsStr,
    name: Option<&Path>,
    folder: Option<&Path>,
    timeout: Duration,
) -> Option<Value> {
    if timeout.is_zero() {
        return None;
    }
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "status", "--json"])
        .current_dir(std::env::temp_dir());
    match name {
        Some(name) => cmd.env(FOLDER, name),
        None => cmd.env_remove(FOLDER),
    };
    // With a key in the environment, it answers for the key.
    for (name, _) in crate::claude_payer::left_out(|name| std::env::var_os(name)) {
        cmd.env_remove(name);
    }
    let (exit, bytes) = crate::native_output::read(cmd, timeout, 65536).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(folder) = folder
        && let Some(actual) = v.get("configDirectory").and_then(Value::as_str)
        && Path::new(actual).canonicalize().ok()? != folder.canonicalize().ok()?
    {
        return None;
    }
    let logged_in = v.get("loggedIn")?.as_bool()?;
    (exit.success() || (!logged_in && exit.code() == Some(1))).then_some(v)
}

/// The person's own folder, `~/.claude`.
///
/// On a Mac, Claude Code can keep two logins for it. The name of a login in the keychain
/// depends on whether `CLAUDE_CONFIG_DIR` is set, even when it names the folder that Claude
/// Code uses anyway. `claude auth login` in a terminal makes the login without the name, and
/// Vapor 0.7 could make the one with it. So Vapor asks at both places, and it remembers which
/// one to use, because the start of a session must not wait for two answers.
struct Own {
    home: PathBuf,
    folder: PathBuf,
}

impl Own {
    fn of(folder: &Path) -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let own = home.join(".claude");
        (home.is_absolute() && same_folder(folder, &own)).then_some(Self { home, folder: own })
    }

    fn ask(&self, bin: &OsStr, named: bool, timeout: Duration) -> Option<Value> {
        let name = named.then_some(self.folder.as_path());
        ask(bin, name, Some(&self.folder), timeout)
    }

    /// Asks at both places, and remembers the one that has this login.
    fn find(&self, bin: &OsStr, timeout: Duration) -> (bool, Option<Value>) {
        let [without, with] = [false, true].map(|named| self.ask(bin, named, timeout));
        let signed_in = |answer: &Option<Value>| {
            let answer = answer
                .as_ref()
                .and_then(|answer| answer["loggedIn"].as_bool());
            answer == Some(true)
        };
        let (saved_without, saved_with) = self.saved();
        let saved = saved_with.as_ref().or(saved_without.as_ref());
        let address = saved.and_then(|row| address_in_name(&row.label));
        let is_theirs = |answer: &Option<Value>| match status_login(answer.as_ref()) {
            StatusLogin::SignedIn(email) => address.is_some_and(|a| a.eq_ignore_ascii_case(&email)),
            _ => false,
        };
        // Another login was saved without a folder, so it has the place without the name.
        let taken = saved_without.is_some() && saved_with.is_some() && !is_theirs(&without);
        let named = match (signed_in(&without) && !taken, signed_in(&with)) {
            (true, true) if is_theirs(&without) != is_theirs(&with) => is_theirs(&with),
            // Vapor 0.7 named the folder only for a login that it had saved with one.
            (true, true) => self.last().map_or(saved_with.is_some(), |(named, _)| named),
            // When nobody is signed in, the next `claude auth login` counts.
            (_, with) => with || taken,
        };
        let both_answered = without.is_some() && with.is_some();
        let answer = if named { with } else { without };
        let found = signed_in(&answer);
        self.note(named, found && both_answered);
        // A place that gave no answer can still have the login, so nobody is signed out yet.
        (named, answer.filter(|_| found || both_answered))
    }

    /// The first logins that Vapor saved for this folder: without it, and with it.
    fn saved(&self) -> (Option<AccountRecord>, Option<AccountRecord>) {
        #[derive(serde::Deserialize)]
        struct Pool {
            accounts: Vec<AccountRecord>,
        }
        let pool = std::fs::read(self.home.join(".config/vapor/pool.json")).unwrap_or_default();
        let rows =
            serde_json::from_slice::<Pool>(&pool).map_or_else(|_| Vec::new(), |p| p.accounts);
        let installation = crate::host_identity::load_host_id(&self.home);
        let hostname = crate::host_identity::local_hostname();
        let (mut without, mut with) = (None, None);
        for row in rows {
            if row.provider != ProviderKind::Claude
                || !crate::host_identity::local_enrollment(&row, installation.as_ref(), &hostname)
            {
                continue;
            }
            let first = match row.config_dir.as_deref().filter(|dir| !dir.is_empty()) {
                None => &mut without,
                Some(dir) if Own::of(Path::new(dir)).is_some() => &mut with,
                Some(_) => continue,
            };
            first.get_or_insert(row);
        }
        (without, with)
    }

    fn notes() -> Option<PathBuf> {
        Some(vapor_os::paths::state_dir()?.join("claude-login-place"))
    }

    /// Which place had the login last time, and whether that still counts.
    fn last(&self) -> Option<(bool, bool)> {
        let note = std::fs::read_to_string(Self::notes()?).ok()?;
        let (place, counts) = match note.strip_suffix("?") {
            Some(place) => (place, false),
            None => (note.as_str(), true),
        };
        match place {
            "named" => Some((true, counts)),
            "unnamed" => Some((false, counts)),
            _ => None,
        }
    }

    /// Without the note, Vapor asks again next time.
    fn note(&self, named: bool, counts: bool) {
        if self.last() == Some((named, counts)) {
            return;
        }
        let place = if named { "named" } else { "unnamed" };
        let doubt = if counts { "" } else { "?" };
        if let Some(path) = Self::notes()
            && let Some(folder) = path.parent()
            && vapor_os::private_file::create_dir(folder, true).is_ok()
        {
            let _ = std::fs::write(&path, format!("{place}{doubt}"));
        }
    }
}

/// Who a profile is signed in to, as `claude auth status --json` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusLogin {
    /// Signed in, with this email address.
    SignedIn(String),
    /// The client says no one is signed in.
    SignedOut,
    /// No usable answer: the command failed, timed out, or named no email address.
    Unknown,
}

/// The login a `claude auth status --json` answer names, read from its `loggedIn` and
/// `email` fields only. `status` is what [`status`] returned.
pub fn status_login(status: Option<&Value>) -> StatusLogin {
    let Some(status) = status else {
        return StatusLogin::Unknown;
    };
    match status.get("loggedIn").and_then(Value::as_bool) {
        Some(false) => StatusLogin::SignedOut,
        Some(true) => status
            .get("email")
            .and_then(Value::as_str)
            .and_then(vapor_proto::login_address)
            .map_or(StatusLogin::Unknown, |email| {
                StatusLogin::SignedIn(email.to_owned())
            }),
        None => StatusLogin::Unknown,
    }
}

pub fn unverified() -> AccountReadiness {
    AccountReadiness::Limited {
        resets_at_secs: None,
        reason: UNVERIFIED.into(),
    }
}

/// Only positive sign-in restores an auth-related restriction. An unreadable
/// status leaves an existing enrollment and all operator-owned holds intact.
pub fn updated(
    previous: &AccountReadiness,
    observed: &AccountReadiness,
) -> Option<AccountReadiness> {
    let owned = matches!(
        previous,
        AccountReadiness::Ready | AccountReadiness::SignedOut
    ) || matches!(previous, AccountReadiness::Limited { resets_at_secs:None, reason } if reason == UNVERIFIED);
    (owned
        && previous != observed
        && matches!(
            observed,
            AccountReadiness::Ready | AccountReadiness::SignedOut
        ))
    .then(|| observed.clone())
}

pub fn local_profile(home: &Path, profile: &Path) -> bool {
    profile.is_absolute()
        && (profile == home.join(".claude")
            || std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|d| Path::new(&d) == profile)
            || profile
                .parent()
                .is_some_and(|p| p == home.join(".config/vapor/profiles/claude"))
            || profile.is_dir())
}

pub fn bin() -> String {
    std::env::var("VAPOR_CLAUDE_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| "claude".into())
}

pub fn readiness(status: Option<&Value>) -> AccountReadiness {
    match status.and_then(|v| v["loggedIn"].as_bool()) {
        Some(true) => AccountReadiness::Ready,
        Some(false) => AccountReadiness::SignedOut,
        None => unverified(),
    }
}

/// Native status can qualify only the current user's supported profile source.
pub fn enrolled_profile<'a>(row: &'a AccountRecord, home: &Path) -> Option<&'a Path> {
    let path = Path::new(row.config_dir.as_ref()?);
    (row.provider == ProviderKind::Claude
        && std::env::var_os("HOME").is_some_and(|p| Path::new(&p) == home)
        && local_profile(home, path))
    .then_some(path)
}

/// The folder that the person's shell names as Claude Code's own. In a session that Vapor
/// started, the variable names the folder of that session's login, so there it says nothing
/// about the person.
pub fn inherited_profile() -> Option<PathBuf> {
    if std::env::var_os("VAPOR_ACCOUNT_ID").is_some() {
        return None;
    }
    std::env::var_os(FOLDER)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// Whether native status can qualify a harness enrolled with no directory. Only the
/// current user's profile counts, and only once the client has created it, so asking
/// never creates one.
///
/// The answer describes the calling process's environment, as the meter read for such
/// a harness does. A session started from a shell that names another profile, or that
/// signs in through its own variables, can differ; enroll that profile by its directory
/// to have it checked as itself.
pub fn enrolled_default(row: &AccountRecord, home: &Path) -> bool {
    row.provider == ProviderKind::Claude
        && row.config_dir.is_none()
        && std::env::var_os("HOME").is_some_and(|p| Path::new(&p) == home)
        && match inherited_profile() {
            Some(dir) => dir.is_dir(),
            None => home.join(".claude").is_dir() || home.join(".claude.json").is_file(),
        }
}

/// The client's answer for the profile [`enrolled_default`] describes.
pub fn default_status(bin: &str, timeout: Duration) -> Option<Value> {
    status_for_profile(bin, inherited_profile().as_deref(), timeout)
}

/// A full account edit, repeated hold, or removal supersedes a pending unhold.
pub fn finish_unhold(
    ledger: &mut PoolLedger,
    id: &AccountId,
    revision: Option<u64>,
    native: Option<AccountReadiness>,
    now_secs: u64,
) -> Option<AccountRecord> {
    if ledger.account_revision(id) != revision {
        return ledger.get_account(id).cloned();
    }
    let clear = native.as_ref().is_some_and(|next| {
        *next != AccountReadiness::Ready
            || ledger
                .get_account(id)
                .is_some_and(|r| r.readiness != AccountReadiness::Ready)
    });
    let readiness = native.unwrap_or_else(|| {
        ledger
            .get_account(id)
            .filter(|row| vapor_core::ranking::lifts_at(&row.readiness).is_some())
            .map(vapor_core::lease::provider_readiness)
            .map_or(AccountReadiness::Ready, std::borrow::Cow::into_owned)
    });
    let mut row = ledger.release_account_hold(id, readiness, now_secs)?;
    if clear && row.usage.is_some() {
        row = ledger.clear_account_usage(id)?;
    }
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(provider: ProviderKind, config_dir: Option<&str>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId("fixture".into()),
            label: "Fixture".into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: config_dir.map(str::to_owned),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn only_a_claude_harness_with_no_directory_in_this_users_home_uses_the_default_profile() {
        let own = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let other = Path::new("/nonexistent/another-users-home");
        // Another user's home is never this process's default profile.
        assert!(!enrolled_default(&row(ProviderKind::Claude, None), other));
        if let Some(home) = own.as_deref() {
            // A named directory is checked as that directory, and other clients not at all.
            assert!(!enrolled_default(
                &row(ProviderKind::Claude, Some("/tmp")),
                home
            ));
            assert!(!enrolled_default(&row(ProviderKind::Codex, None), home));
        }
    }

    /// Like Claude Code on a Mac, this keeps two logins for `~/.claude`: one for a command
    /// that names the folder, and one for a command that doesn't.
    const TWO_LOGINS: &str = r#"#!/bin/sh
place=without
[ -z "$CLAUDE_CONFIG_DIR" ] || place=with
who=$(cat "$HOME/$place") || exit 2
[ "$who" != nobody ] || { echo '{"loggedIn":false}'; exit 1; }
echo "{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"$who\"}"
"#;

    #[test]
    fn a_login_in_the_persons_own_folder_is_found_at_either_place() {
        const TEST: &str =
            "claude_auth::tests::a_login_in_the_persons_own_folder_is_found_at_either_place";
        const CHILD: &str = "VAPOR_TEST_CLAUDE_PLACE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = crate::claude_usage::PrivateTempDir::create().unwrap();
            let bin = home.path().join("claude");
            vapor_test_support::write_ready_script(&bin, TWO_LOGINS, 0o755);
            let ended = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .envs([(CHILD, "1"), ("PATH", "/usr/bin:/bin")])
                .env("HOME", home.path())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            let failed = String::from_utf8_lossy(&ended.stderr);
            assert!(
                ended.status.success() && said.contains("1 passed"),
                "{said}\n{failed}"
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let own = home.join(".claude");
        std::fs::create_dir(&own).unwrap();
        let bin = home.join("claude").to_str().unwrap().to_owned();
        let (ann, bob) = ("ann@example.com", "bob@example.com");
        // Without a file, the client fails at that place.
        let is_signed_in = |without: Option<&str>, with: Option<&str>| {
            for (place, who) in [("without", without), ("with", with)] {
                let _ = std::fs::remove_file(home.join(place));
                if let Some(who) = who {
                    std::fs::write(home.join(place), who).unwrap();
                }
            }
        };
        let saved = |rows: &[(&str, bool)]| {
            let rows: Vec<_> = rows
                .iter()
                .map(|(name, named)| {
                    let folder = named.then(|| own.to_str().unwrap());
                    let mut row = row(ProviderKind::Claude, folder);
                    row.label = (*name).to_owned();
                    row
                })
                .collect();
            let folder = home.join(".config/vapor");
            std::fs::create_dir_all(&folder).unwrap();
            let pool = json!({ "accounts": rows }).to_string();
            std::fs::write(folder.join("pool.json"), pool).unwrap();
        };
        let found = || {
            let status = status(&bin, &own, ASK_WITHIN);
            (
                folder_to_name(&bin, &own).is_some(),
                status_login(status.as_ref()),
            )
        };
        let login = |email: &str| StatusLogin::SignedIn(email.to_owned());

        // Nobody is signed in, so the next `claude auth login` counts.
        is_signed_in(Some("nobody"), Some("nobody"));
        assert_eq!(found(), (false, StatusLogin::SignedOut));
        is_signed_in(Some(ann), Some("nobody"));
        assert_eq!(found(), (false, login(ann)));
        // The remembered place says that nobody is signed in, so Vapor asks at the other one.
        is_signed_in(Some("nobody"), Some(ann));
        assert_eq!(found(), (true, login(ann)));
        // Both are signed in. The login's own address decides, but only after a sign-in: a
        // session's start must not ask twice.
        saved(&[("bob@example.com (local)", true)]);
        is_signed_in(Some(bob), Some(ann));
        assert_eq!(found(), (true, login(ann)));
        ask_again(&own);
        assert_eq!(found(), (false, login(bob)));
        is_signed_in(Some(ann), Some(bob));
        ask_again(&own);
        assert_eq!(found(), (true, login(bob)));
        // Another login was saved without a folder, so it has the first place.
        saved(&[(ann, false), ("Work", true)]);
        is_signed_in(Some(ann), Some("nobody"));
        assert_eq!(found(), (true, StatusLogin::SignedOut));
        // One place gives no answer, so nobody knows whether the login is gone.
        saved(&[]);
        is_signed_in(None, Some("nobody"));
        assert_eq!(found().1, StatusLogin::Unknown);

        // [usage.actions] Email alone cannot choose between two different logins here.
        let settings = |dir: &Path, address: &str| {
            let note = json!({"oauthAccount": {"emailAddress": address}});
            std::fs::write(dir.join(SETTINGS), note.to_string()).unwrap();
        };
        assert_eq!(folder_for_address(ann, &home), None);
        settings(&own, ann);
        assert_eq!(folder_for_address(ann, &home).as_ref(), Some(&own));
        settings(&home, bob);
        assert_eq!(folder_for_address(ann, &home), None);
        assert_eq!(folder_for_address(bob, &home), None);
    }

    #[test]
    fn the_status_login_is_the_signed_in_email_or_nothing() {
        let signed_in =
            json!({"loggedIn": true, "authMethod": "claude.ai", "email": " User@Example.com "});
        assert_eq!(
            status_login(Some(&signed_in)),
            StatusLogin::SignedIn("User@Example.com".into())
        );
        assert_eq!(
            status_login(Some(&json!({"loggedIn": false, "authMethod": "none"}))),
            StatusLogin::SignedOut
        );
        for unusable in [
            json!({"loggedIn": true, "authMethod": "api_key"}),
            json!({"loggedIn": true, "email": "no-at-sign"}),
            json!({"loggedIn": true, "email": "two@at@signs"}),
            json!({"loggedIn": true, "email": "a b@example.com"}),
            json!({"loggedIn": true, "email": "@example.com"}),
            json!({"loggedIn": true, "email": 7}),
            json!({"email": "user@example.com"}),
        ] {
            assert_eq!(
                status_login(Some(&unusable)),
                StatusLogin::Unknown,
                "{unusable}"
            );
        }
        assert_eq!(status_login(None), StatusLogin::Unknown);
    }

    #[test]
    fn local_profile_recognizes_existing_custom_dirs_and_rejects_missing_or_relative_paths() {
        let dir = crate::claude_usage::PrivateTempDir::create().unwrap();
        let home = dir.path();
        let custom = home.join("custom/profile/config");
        std::fs::create_dir_all(&custom).unwrap();
        let regular_file = home.join("not-a-dir");
        std::fs::write(&regular_file, b"").unwrap();

        assert!(local_profile(home, &home.join(".claude")));
        assert!(local_profile(
            home,
            &home.join(".config/vapor/profiles/claude/work")
        ));
        assert!(local_profile(home, &custom));
        assert!(!local_profile(home, &home.join("missing")));
        assert!(!local_profile(home, &regular_file));
        assert!(!local_profile(home, Path::new("relative/profile")));
    }
}
