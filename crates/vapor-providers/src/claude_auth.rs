//! Observe the native CLI's view of a local Claude profile. Its credential store
//! may include environment tokens or the OS keychain.
use serde_json::Value;
use std::{path::Path, process::Command, time::Duration};
use vapor_core::PoolLedger;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};

pub const UNVERIFIED: &str = "Claude sign-in unverified";

pub fn status(bin: &str, profile: &Path, timeout: Duration) -> Option<Value> {
    if timeout.is_zero() {
        return None;
    }
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "status", "--json"])
        .env("CLAUDE_CONFIG_DIR", profile)
        .current_dir(std::env::temp_dir());
    let (exit, bytes) = crate::native_output::read(cmd, timeout, 65536).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(actual) = v.get("configDirectory").and_then(Value::as_str)
        && Path::new(actual).canonicalize().ok()? != profile.canonicalize().ok()?
    {
        return None;
    }
    let logged_in = v.get("loggedIn")?.as_bool()?;
    (exit.success() || (!logged_in && exit.code() == Some(1))).then_some(v)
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
                .is_some_and(|p| p == home.join(".config/vapor/profiles/claude")))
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

/// A full account edit, repeated hold, or removal supersedes a pending unhold.
pub fn finish_unhold(
    ledger: &mut PoolLedger,
    id: &AccountId,
    revision: Option<u64>,
    native: Option<AccountReadiness>,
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
    let mut row = ledger.set_account_readiness(id, native.unwrap_or(AccountReadiness::Ready))?;
    if clear && row.usage.is_some() {
        row = ledger.clear_account_usage(id)?;
    }
    Some(row)
}
