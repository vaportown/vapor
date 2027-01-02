// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Discover local Claude Code, Codex, Antigravity, and Grok Build
//! sign-ins for `vapor harness import`.
//!
//! Scans standard default CLI locations (never mutating credentials or reading tokens):
//! 1. **Claude Code:** `$CLAUDE_CONFIG_DIR` (if the person's shell sets it) and `<home_dir>/.claude` (or `<home_dir>/.claude.json`).
//! 2. **Codex:** `$CODEX_HOME` (if set) and `<home_dir>/.codex`.
//! 3. **Antigravity (`agy`):** `<home_dir>/.gemini/antigravity-cli` (or `VAPOR_AGY_BIN` when set).
//! 4. **Grok Build:** ask the unified CLI about `$GROK_HOME` and `<home_dir>/.grok`.
//! 5. **Harness configuration folders Vapor manages:** `<home_dir>/.config/vapor/profiles/<claude|codex>/*`.

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use std::{fs, io};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, HostId, ProviderKind};

/// Build the same login for interactive setup and native discovery. [usage.actions]
pub fn signed_in(
    provider: ProviderKind,
    folder: Option<&Path>,
    email: &str,
    subject: Option<&str>,
) -> AccountRecord {
    use vapor_proto::{ExclusiveSlotMeta, ExclusiveSlotState};
    let mut row = AccountRecord {
        facets: Default::default(),
        id: default_harness_id(provider, email)
            .unwrap_or_else(|| AccountId(format!("{}:login", provider_id_prefix(provider)))),
        label: email.to_owned(),
        provider,
        host_id: None,
        pinned_host: None,
        config_dir: folder.map(|folder| folder.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: crate::adapter_for(provider).supports_images(),
    };
    if provider == ProviderKind::Grok
        && let Some(key) = subject
    {
        crate::grok::bind(&mut row, key);
    }
    if provider == ProviderKind::Antigravity {
        // Somebody is signed in to it, so this is the login that Antigravity uses.
        ExclusiveSlotMeta {
            state: ExclusiveSlotState::Active,
            email: Some(email.to_ascii_lowercase()),
            browser_profile: None,
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut row);
    }
    row
}

/// Discover local accounts under `home_dir` through their clients.
///
/// Returns deduplicated [`AccountRecord`] entries sorted deterministically by [`AccountId`].
pub fn discover_local_accounts(home_dir: &Path) -> Vec<AccountRecord> {
    discover(home_dir, true)
}

pub(crate) fn discover(home_dir: &Path, include_grok: bool) -> Vec<AccountRecord> {
    if std::env::var_os("HOME").as_deref().map(Path::new) != Some(home_dir) {
        return discover_local_accounts_with_env(home_dir, None, None, false);
    }
    let claude_env = crate::claude_auth::inherited_profile();
    let codex_env = std::env::var("CODEX_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let agy_env_set = std::env::var(crate::installation(ProviderKind::Antigravity).binary_env)
        .ok()
        .is_some_and(|s| !s.trim().is_empty());

    let mut accounts = discover_local_accounts_with_env(
        home_dir,
        claude_env.as_deref(),
        codex_env.as_deref(),
        agy_env_set,
    );
    if include_grok
        && let Ok(program) = crate::grok::verified_program(&crate::program(ProviderKind::Grok))
    {
        let default = home_dir.join(crate::installation(ProviderKind::Grok).folder);
        let dirs = crate::inherited_profile(ProviderKind::Grok)
            .into_iter()
            .chain([default]);
        discover_grok(&mut accounts, &program, dirs);
    }
    accounts
}

fn discover_grok(
    accounts: &mut Vec<AccountRecord>,
    program: &Path,
    dirs: impl Iterator<Item = PathBuf>,
) {
    let mut seen = BTreeSet::new();
    let mut ids = accounts.iter().map(|row| row.id.clone()).collect();
    let mut subjects = BTreeSet::new();
    for folder in dirs {
        if !folder.is_dir()
            || !seen.insert(folder.canonicalize().unwrap_or_else(|_| folder.clone()))
        {
            continue;
        }
        let Ok(Some(person)) = crate::grok::whoami(program, &folder, crate::LOGIN_STATUS_TIMEOUT)
        else {
            continue;
        };
        if !subjects.insert(person.key.clone()) {
            continue;
        }
        let mut record = signed_in(
            ProviderKind::Grok,
            Some(&folder),
            &person.email,
            Some(&person.key),
        );
        record.id = next_unique_account_id(record.id, &ids);
        ids.insert(record.id.clone());
        accounts.push(record);
    }
    accounts.sort_by(|a, b| a.id.cmp(&b.id));
}

/// Deterministic variant of [`discover_local_accounts`] for unit testing with explicit env inputs.
pub fn discover_local_accounts_with_env(
    home_dir: &Path,
    claude_config_dir_env: Option<&Path>,
    codex_home_env: Option<&Path>,
    agy_env_set: bool,
) -> Vec<AccountRecord> {
    let mut accounts = Vec::new();
    let mut seen_ids: BTreeSet<AccountId> = BTreeSet::new();
    let mut seen_dirs: BTreeSet<(ProviderKind, PathBuf)> = BTreeSet::new();

    discover_default_claude(
        home_dir,
        claude_config_dir_env,
        &mut accounts,
        &mut seen_ids,
        &mut seen_dirs,
    );
    discover_default_codex(
        home_dir,
        codex_home_env,
        &mut accounts,
        &mut seen_ids,
        &mut seen_dirs,
    );
    discover_local_antigravity(
        home_dir,
        agy_env_set,
        &mut accounts,
        &mut seen_ids,
        &mut seen_dirs,
    );
    discover_vapor_profiles(home_dir, &mut accounts, &mut seen_ids, &mut seen_dirs);

    accounts.sort_by(|a, b| a.id.cmp(&b.id));
    accounts
}

fn push_unique(
    record: AccountRecord,
    accounts: &mut Vec<AccountRecord>,
    seen_ids: &mut BTreeSet<AccountId>,
    seen_dirs: &mut BTreeSet<(ProviderKind, PathBuf)>,
) {
    if let Some(dir) = &record.config_dir {
        let path = PathBuf::from(dir);
        let key = (record.provider, path.canonicalize().unwrap_or(path));
        if seen_dirs.contains(&key) {
            return;
        }
        seen_dirs.insert(key);
    }

    let mut candidate = record;
    candidate.id = next_unique_account_id(candidate.id, seen_ids);
    seen_ids.insert(candidate.id.clone());
    accounts.push(candidate);
}

fn discover_default_claude(
    home_dir: &Path,
    claude_config_dir_env: Option<&Path>,
    accounts: &mut Vec<AccountRecord>,
    seen_ids: &mut BTreeSet<AccountId>,
    seen_dirs: &mut BTreeSet<(ProviderKind, PathBuf)>,
) {
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(env_dir) = claude_config_dir_env
        && env_dir.is_dir()
    {
        candidates.push((env_dir.to_path_buf(), true));
    }

    let default_dir = home_dir.join(crate::installation(ProviderKind::Claude).folder);
    let default_json = home_dir.join(".claude.json");
    if default_dir.is_dir() || default_json.is_file() {
        candidates.push((default_dir, false));
    }

    for (config_dir, from_env) in candidates {
        let label = extract_claude_label(&config_dir, home_dir).unwrap_or_else(|| {
            if from_env {
                "Claude (env)".to_string()
            } else {
                "Claude (default)".to_string()
            }
        });
        let slug = slugify_email(&label).unwrap_or_else(|| sanitize_id_component(&label));
        let id = if slug == "claude-default" {
            AccountId("claude:default".to_string())
        } else {
            AccountId(format!("claude:{slug}"))
        };

        push_unique(
            AccountRecord {
                facets: Default::default(),
                id,
                label,
                provider: ProviderKind::Claude,
                host_id: None,
                pinned_host: None,
                config_dir: Some(config_dir.to_string_lossy().into_owned()),
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            },
            accounts,
            seen_ids,
            seen_dirs,
        );
    }
}

fn discover_default_codex(
    home_dir: &Path,
    codex_home_env: Option<&Path>,
    accounts: &mut Vec<AccountRecord>,
    seen_ids: &mut BTreeSet<AccountId>,
    seen_dirs: &mut BTreeSet<(ProviderKind, PathBuf)>,
) {
    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(env_dir) = codex_home_env
        && env_dir.is_dir()
    {
        candidates.push((env_dir.to_path_buf(), true));
    }

    let default_dir = home_dir.join(crate::installation(ProviderKind::Codex).folder);
    if default_dir.is_dir()
        && (default_dir.join("auth.json").is_file()
            || default_dir.join("config.toml").is_file()
            || default_dir.join("sessions").is_dir())
    {
        candidates.push((default_dir, false));
    }

    for (config_dir, from_env) in candidates {
        let label = if from_env {
            "Codex (env)"
        } else {
            "Codex (default)"
        }
        .to_string();
        let slug = sanitize_id_component(&label);
        let id = if slug == "codex-default" {
            AccountId("codex:default".to_string())
        } else {
            AccountId(format!("codex:{slug}"))
        };

        push_unique(
            AccountRecord {
                facets: Default::default(),
                id,
                label,
                provider: ProviderKind::Codex,
                host_id: None,
                pinned_host: None,
                config_dir: Some(config_dir.to_string_lossy().into_owned()),
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            },
            accounts,
            seen_ids,
            seen_dirs,
        );
    }
}

fn discover_local_antigravity(
    home_dir: &Path,
    agy_env_set: bool,
    accounts: &mut Vec<AccountRecord>,
    seen_ids: &mut BTreeSet<AccountId>,
    seen_dirs: &mut BTreeSet<(ProviderKind, PathBuf)>,
) {
    let agy_dir = home_dir.join(crate::installation(ProviderKind::Antigravity).folder);
    if !agy_dir.is_dir() && !agy_env_set {
        return;
    }

    let host = local_hostname();
    let config_dir = agy_dir
        .is_dir()
        .then(|| agy_dir.to_string_lossy().into_owned());

    push_unique(
        AccountRecord {
            facets: Default::default(),
            id: AccountId("agy:local".to_string()),
            label: "Antigravity (local)".to_string(),
            provider: ProviderKind::Antigravity,
            host_id: None,
            pinned_host: Some(HostId(host)),
            config_dir,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        },
        accounts,
        seen_ids,
        seen_dirs,
    );
}

fn discover_vapor_profiles(
    home_dir: &Path,
    accounts: &mut Vec<AccountRecord>,
    seen_ids: &mut BTreeSet<AccountId>,
    seen_dirs: &mut BTreeSet<(ProviderKind, PathBuf)>,
) {
    let profiles_root = home_dir.join(".config").join("vapor").join("profiles");
    let layouts = [
        (profiles_root.join("claude"), ProviderKind::Claude),
        (profiles_root.join("codex"), ProviderKind::Codex),
    ];

    let Ok(physical_home) = home_dir.canonicalize() else {
        return;
    };
    for (base, provider) in layouts {
        // Generated profiles must reside under the physical owner home. A symlink is
        // not a declaration that Vapor may operate another application's directory.
        let Ok(relative) = base.strip_prefix(home_dir) else {
            continue;
        };
        if base.canonicalize().ok().as_ref() != Some(&physical_home.join(relative)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|ty| ty.is_dir()))
            .map(|e| e.path())
            .collect();
        subdirs.sort();

        for subdir in subdirs {
            let Some(name) = subdir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let slug = sanitize_id_component(name);
            push_unique(
                AccountRecord {
                    facets: Default::default(),
                    id: AccountId(format!("{}:{slug}", provider_id_prefix(provider))),
                    label: name.to_string(),
                    provider,
                    host_id: None,
                    pinned_host: None,
                    config_dir: Some(subdir.to_string_lossy().into_owned()),
                    readiness: AccountReadiness::Ready,
                    usage: None,
                    active_sessions: 0,
                    active_frontier_sessions: 0,
                    supports_images: true,
                },
                accounts,
                seen_ids,
                seen_dirs,
            );
        }
    }
}

fn extract_claude_label(config_dir: &Path, home_dir: &Path) -> Option<String> {
    let candidates = [
        crate::claude_auth::settings_file(config_dir),
        config_dir.join(".claude.json"),
        home_dir.join(".claude.json"),
    ];
    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(email) = val
            .get("oauthAccount")
            .and_then(|o| o.get("emailAddress"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(email.to_string());
        }
        for key in ["email", "emailAddress"] {
            if let Some(s) = val
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// The address Antigravity is signed in as on this computer, or nothing when it says that
/// nobody is. `agy login --status` needs no terminal and changes nothing.
pub fn antigravity_email(bin: &str, timeout: Duration) -> io::Result<Option<String>> {
    let mut command = Command::new(bin);
    command
        // A question about the login must not start an update of the client.
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(std::env::temp_dir());
    agy_status(command, timeout)
}

pub fn antigravity_email_at(
    bin: &str,
    home: &Path,
    timeout: Duration,
) -> io::Result<Option<String>> {
    let mut command = Command::new(bin);
    command
        .env("HOME", home)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(home);
    agy_status(command, timeout)
}

pub(crate) fn agy_status(mut command: Command, timeout: Duration) -> io::Result<Option<String>> {
    command
        .envs(crate::proxy::client().map_err(io::Error::other)?)
        .args(["login", "--status"]);
    let (exit, answer) = crate::native_output::read(command, timeout, 4096)
        .map_err(|e| crate::agy_profile::check_error(e, "`agy login --status`"))?;
    if exit.code() == Some(1) {
        return Ok(None);
    }
    String::from_utf8_lossy(&answer)
        .split_once("Signed in as ")
        .filter(|_| exit.success())
        .and_then(|(_, rest)| vapor_proto::login_address(rest.split_whitespace().next()?))
        .map(|email| Some(email.to_owned()))
        .ok_or_else(|| io::Error::other("Antigravity named no account"))
}

/// Hostname used for legacy local profile pins.
pub fn local_hostname() -> String {
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Ok(raw) = fs::read_to_string("/etc/hostname") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "local".to_string()
}

/// Short prefix used in default harness IDs.
/// Wire/JSON records continue to use [`ProviderKind::as_str`].
pub const fn provider_id_prefix(provider: ProviderKind) -> &'static str {
    provider.command()
}

/// Whether `id` is the default or legacy local Antigravity harness ID.
pub fn is_local_antigravity_id(id: &str) -> bool {
    matches!(id, "agy:local" | "antigravity:local")
}

/// Deterministically turns an email address into a short, readable ID slug
/// (for example `alice@example.com` -> `alice-example`, `ops@mail.example` -> `ops-mail`).
/// Strips the final domain TLD label when present. Returns `None` for non-email input.
pub fn slugify_email(raw: &str) -> Option<String> {
    let (local, domain) = vapor_proto::login_address(raw)?.split_once('@')?;
    if domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return None;
    }
    let host = domain.rsplit_once('.').map_or(domain, |(head, _)| head);
    if !local.chars().any(|c| c.is_ascii_alphanumeric())
        || !host.chars().any(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(sanitize_id_component(&format!("{local}-{host}")))
}

/// Builds the default harness ID for `provider` from `email` (e.g. `agy:alice-example`).
pub fn default_harness_id(provider: ProviderKind, email: &str) -> Option<AccountId> {
    slugify_email(email).map(|slug| AccountId(format!("{}:{slug}", provider_id_prefix(provider))))
}

/// Returns `base` if unused in `used`, otherwise `base-2`, `base-3`, ...
pub fn next_unique_account_id(base: AccountId, used: &BTreeSet<AccountId>) -> AccountId {
    if !used.contains(&base) {
        return base;
    }
    let mut idx = 2usize;
    loop {
        let candidate = AccountId(format!("{}-{idx}", base.0));
        if !used.contains(&candidate) {
            return candidate;
        }
        idx += 1;
    }
}

pub fn sanitize_id_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "account".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(name: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-import-test-{name}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_standard_claude_codex_and_antigravity_sign_ins() {
        let home = unique_temp_dir("standard");

        let claude_dir = home.join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"dev@example.com"}}"#,
        )
        .unwrap();

        let codex_dir = home.join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("auth.json"),
            r#"{"email":"codex@example.com"}"#,
        )
        .unwrap();

        let agy_dir = home.join(".gemini/antigravity-cli");
        fs::create_dir_all(&agy_dir).unwrap();

        let accounts = discover_local_accounts_with_env(&home, None, None, false);
        assert_eq!(accounts.len(), 3);

        let claude = accounts
            .iter()
            .find(|a| a.provider == ProviderKind::Claude)
            .unwrap();
        assert_eq!(claude.id, AccountId("claude:dev-example".to_string()));
        assert_eq!(claude.label, "dev@example.com");
        assert_eq!(
            claude.config_dir.as_deref(),
            Some(claude_dir.to_string_lossy().as_ref())
        );

        let codex = accounts
            .iter()
            .find(|a| a.provider == ProviderKind::Codex)
            .unwrap();
        assert_eq!(codex.label, "Codex (default)");
        assert_eq!(
            codex.config_dir.as_deref(),
            Some(codex_dir.to_string_lossy().as_ref())
        );

        let agy = accounts
            .iter()
            .find(|a| a.provider == ProviderKind::Antigravity)
            .unwrap();
        assert_eq!(agy.id, AccountId("agy:local".to_string()));
        assert!(!agy.supports_images);
        assert!(agy.pinned_host.is_some());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn discovers_env_override_dirs_and_vapor_managed_profiles() {
        let home = unique_temp_dir("env-and-profiles");
        let custom_claude = home.join("custom-claude");
        let custom_codex = home.join("custom-codex");
        fs::create_dir_all(&custom_claude).unwrap();
        fs::create_dir_all(&custom_codex).unwrap();

        let vapor_work = home.join(".config/vapor/profiles/claude/work");
        fs::create_dir_all(&vapor_work).unwrap();

        let accounts = discover_local_accounts_with_env(
            &home,
            Some(&custom_claude),
            Some(&custom_codex),
            true,
        );
        assert_eq!(accounts.len(), 4);
        assert!(
            accounts
                .iter()
                .any(|a| a.id == AccountId("claude:work".to_string()))
        );
        assert!(
            accounts
                .iter()
                .any(|a| a.id == AccountId("agy:local".to_string()))
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn slugify_email_produces_short_deterministic_ids() {
        for (input, expected) in [
            ("alice@example.com", Some("alice-example")),
            ("bob@mail.example", Some("bob-mail")),
            ("studio.ops@example.net", Some("studio-ops-example")),
            ("  Dev+Tag@Sub.Example.ORG ", Some("dev-tag-sub-example")),
            ("user@localhost", Some("user-localhost")),
            ("not-an-email", None),
            ("@example.com", None),
            ("user@", None),
            ("a@b@c.com", None),
            ("user name@example.com", None),
            ("...@example.com", None),
            ("user@.com", None),
            ("user@example.com.", None),
            ("user@a..example.com", None),
        ] {
            assert_eq!(slugify_email(input).as_deref(), expected, "input={input}");
        }
        assert_eq!(
            default_harness_id(ProviderKind::Antigravity, "alice@example.com"),
            Some(AccountId("agy:alice-example".into()))
        );
        assert_eq!(
            default_harness_id(ProviderKind::Codex, "bob@mail.example"),
            Some(AccountId("codex:bob-mail".into()))
        );
        let mut used = BTreeSet::new();
        used.insert(AccountId("agy:alice-example".into()));
        used.insert(AccountId("agy:alice-example-2".into()));
        assert_eq!(
            next_unique_account_id(AccountId("agy:alice-example".into()), &used),
            AccountId("agy:alice-example-3".into())
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(128))]

        #[test]
        fn slugify_email_is_deterministic_and_strictly_normalized(
            local in "[a-zA-Z0-9._+-]{1,24}",
            domain in "[a-zA-Z0-9-]{1,16}\\.[a-zA-Z]{2,8}"
        ) {
            let email = format!("{local}@{domain}");
            let first = slugify_email(&email);
            let second = slugify_email(&format!("  {}  ", email.to_uppercase()));
            proptest::prop_assert_eq!(&first, &second);
            if let Some(slug) = first {
                proptest::prop_assert!(!slug.is_empty());
                proptest::prop_assert!(!slug.starts_with('-'));
                proptest::prop_assert!(!slug.ends_with('-'));
                proptest::prop_assert!(!slug.contains("--"));
                proptest::prop_assert!(slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
                // Idempotent through sanitize_id_component.
                proptest::prop_assert_eq!(sanitize_id_component(&slug), slug);
            }
        }

        #[test]
        fn next_unique_account_id_never_collides(
            base in "[a-z]{1,8}:[a-z0-9-]{1,12}",
            existing_suffixes in proptest::collection::vec(0usize..8, 0..10)
        ) {
            let base_id = AccountId(base.clone());
            let mut used = BTreeSet::new();
            for s in existing_suffixes {
                if s == 0 {
                    used.insert(base_id.clone());
                } else {
                    used.insert(AccountId(format!("{base}-{s}")));
                }
            }
            let picked = next_unique_account_id(base_id.clone(), &used);
            let prefix = format!("{base}-");
            proptest::prop_assert!(!used.contains(&picked));
            proptest::prop_assert!(picked == base_id || picked.0.starts_with(&prefix));
        }
    }

    #[test]
    fn returns_empty_when_nothing_is_signed_in() {
        let home = unique_temp_dir("empty");
        let accounts = discover_local_accounts_with_env(&home, None, None, false);
        assert!(accounts.is_empty());
        let _ = fs::remove_dir_all(&home);
    }
}
