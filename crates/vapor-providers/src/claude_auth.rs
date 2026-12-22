// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Observe the native CLI's view of a local Claude profile. Its credential store
//! may include environment tokens or the OS keychain.
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use vapor_core::PoolLedger;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};

pub const UNVERIFIED: &str = "Claude sign-in unverified";

pub fn status(bin: &str, profile: &Path, timeout: Duration) -> Option<Value> {
    status_for_profile(bin, Some(profile), timeout)
}

pub fn status_for_profile(bin: &str, profile: Option<&Path>, timeout: Duration) -> Option<Value> {
    if timeout.is_zero() {
        return None;
    }
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "status", "--json"])
        .current_dir(std::env::temp_dir());
    match profile {
        Some(profile) => {
            cmd.env("CLAUDE_CONFIG_DIR", profile);
        }
        None => {
            cmd.env_remove("CLAUDE_CONFIG_DIR");
        }
    }
    let (exit, bytes) = crate::native_output::read(cmd, timeout, 65536).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(profile) = profile
        && let Some(actual) = v.get("configDirectory").and_then(Value::as_str)
        && Path::new(actual).canonicalize().ok()? != profile.canonicalize().ok()?
    {
        return None;
    }
    let logged_in = v.get("loggedIn")?.as_bool()?;
    (exit.success() || (!logged_in && exit.code() == Some(1))).then_some(v)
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

/// The profile a harness with no directory uses: the one `CLAUDE_CONFIG_DIR` names for
/// this process, or the client's default when it names none.
pub fn inherited_profile() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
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

    #[test]
    fn only_a_claude_harness_with_no_directory_in_this_users_home_uses_the_default_profile() {
        let row = |provider, config_dir: Option<&str>| AccountRecord {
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
        };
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
