// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! An Antigravity login with its own home, credential store, and embedded server.
//! [usage.actions] Only Antigravity reads or writes the credential. A folder
//! alone says nothing about which account the client will use.

use std::io::{self, Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use vapor_os::private_file;
use vapor_proto::{AccountRecord, AgyProfile};

// File storage is a client option, not a stable part of the CLI. Qualify each release
// with an empty home and a running shared login before relying on that option.
pub const VERSION: &str = AgyProfile::VERSION;
const TREE: &str = ".config/vapor/profiles/agy";
const DATA: &str = ".gemini/antigravity-cli";
const CREDENTIAL: &str = "antigravity-oauth-token-unified";
const UNSAFE: &str = "Check the owner and permissions of the private Antigravity folder.";
const CHANGED: &str = "The private Antigravity login changed. Sign in to that login again.";

/// These can select a different account, provider, or shared process in a parent shell.
pub const REMOVE: &[&str] = &[
    "AGY_ADC_AUTH",
    "AGY_CLI_TOKEN_SEEDED",
    "AGY_CLI_VERSION_OVERRIDE",
    "AGY_ENABLE_SHARED_SERVER",
    "ANTIGRAVITY_APP_DATA_DIR",
    "ANTIGRAVITY_GEMINI_DIR",
    "ANTIGRAVITY_PLUGIN_CLI_CONFIG_DIR",
    "ANTIGRAVITY_PLUGIN_CLI_TOKEN",
    "GEMINI_HOME",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

fn invalid() -> Error {
    Error::new(ErrorKind::InvalidInput, UNSAFE)
}

fn folder_is_safe(path: &Path, private: bool) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || !private_file::trusted_config(&meta, false)
        || private && private_file::is_private(&meta) != Some(true)
    {
        return Err(invalid());
    }
    Ok(())
}

fn root(home: &Path, make: bool) -> io::Result<PathBuf> {
    let mut at = home.canonicalize()?;
    for part in TREE.split('/') {
        at.push(part);
        if make && !at.try_exists()? {
            private_file::create_dir(&at, true)?;
        }
        folder_is_safe(&at, part == "agy")?;
    }
    Ok(at)
}

/// Make a new home. A failed sign-in can never overwrite a login or a conversation.
pub fn create(home: &Path) -> io::Result<PathBuf> {
    let dir = root(home, true)?.join(format!("{:032x}", rand::random::<u128>()));
    private_file::create_dir(&dir, false)?;
    let config = dir.join(DATA);
    private_file::create_dir(&config, true)?;
    Ok(config)
}

pub fn folder(config: &Path) -> io::Result<&str> {
    let name = config
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?;
    if !config.ends_with(DATA)
        || name.len() != 32
        || !name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid());
    }
    Ok(name)
}

/// The request only names a single generated directory. Resolve it on this machine.
pub fn resolve(home: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = root(home, false)?.join(name);
    let config = dir.join(DATA);
    if folder(&config)? != name {
        return Err(invalid());
    }
    folder_is_safe(&dir, true)?;
    folder_is_safe(&dir.join(".gemini"), false)?;
    folder_is_safe(&config, false)?;
    // Refuse a substitution without opening the credential.
    match std::fs::symlink_metadata(config.join(CREDENTIAL)) {
        Ok(meta) if !meta.is_file() || !private_file::trusted_config(&meta, false) => {
            return Err(invalid());
        }
        Err(err) if err.kind() != ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    Ok(config)
}

fn validate(home: &Path, config: &Path) -> io::Result<PathBuf> {
    if resolve(home, folder(config)?)? != config {
        return Err(invalid());
    }
    if let Some(input) = crate::connection_launch::read_config(&config.join("settings.json"))? {
        let settings: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&input).map_err(|_| invalid())?;
        if settings
            .get("modelProvider")
            .is_some_and(|v| v.as_str() != Some(""))
            || settings.contains_key("customModelsConfig")
        {
            return Err(Error::other(
                "The private Antigravity settings select another provider.",
            ));
        }
    }
    Ok(config.ancestors().nth(2).ok_or_else(invalid)?.to_owned())
}

fn command(bin: &str, dir: &Path) -> Command {
    let mut cmd = Command::new(bin);
    for key in REMOVE {
        cmd.env_remove(key);
    }
    cmd.env_remove("AGY_CLI_HIDE_ACCOUNT_INFO")
        .env("HOME", dir)
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(dir);
    cmd
}

fn supported(home: &Path, config: &Path, bin: &str, timeout: Duration) -> io::Result<Command> {
    let dir = validate(home, config)?;
    let mut version = command(bin, &dir);
    version.arg("--version");
    let (exit, output) = crate::native_output::read(version, timeout, 256)
        .map_err(|e| check_error(e, "`agy --version`"))?;
    if !exit.success() || output.trim_ascii() != VERSION.as_bytes() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "Vapor supports separate logins with Antigravity {VERSION}. Check agy --version."
            ),
        ));
    }
    let mut cmd = command(bin, &dir);
    cmd.arg("--no-server");
    Ok(cmd)
}

pub enum SignIn {
    SignedIn(String),
    Prompt(Command),
}

pub(crate) fn check_error(error: Error, step: &str) -> Error {
    if error.kind() == ErrorKind::TimedOut {
        Error::new(
            error.kind(),
            format!("Antigravity timed out during {step}. Try again."),
        )
    } else {
        error
    }
}

/// A new folder must start signed out. Never call logout on a credential whose origin is unknown.
pub fn prepare(
    home: &Path,
    config: &Path,
    bin: &str,
    enrolled: bool,
    timeout: Duration,
) -> io::Result<SignIn> {
    let status = supported(home, config, bin, timeout)?;
    if let Some(email) = crate::import::agy_status(status, timeout)? {
        if enrolled {
            return Ok(SignIn::SignedIn(email.to_ascii_lowercase()));
        }
        return Err(Error::other(
            "Antigravity found a login in the new folder. Vapor stopped before signing in.",
        ));
    }
    let mut command = command(bin, &validate(home, config)?);
    command
        .envs(crate::proxy::client().map_err(Error::other)?)
        .args(["--no-server", "login", "--no-browser"]);
    Ok(SignIn::Prompt(command))
}

/// Repair a misdirected sign-in only after a person names the account to sign
/// out. Check it again in the original, private home after the prompt. The
/// client alone can access the sign-in and must report the home signed out.
pub fn retry_after_confirmation(
    home: &Path,
    row: &AccountRecord,
    confirmed: &str,
    bin: &str,
    timeout: Duration,
) -> io::Result<SignIn> {
    let config = local_config(home, row)?;
    let expected = row.agy_profile().ok_or_else(invalid)?;
    if expected.email.eq_ignore_ascii_case(confirmed) {
        return Err(invalid());
    }
    let stamp = || -> io::Result<_> {
        let meta = std::fs::symlink_metadata(config.join(CREDENTIAL))?;
        if !private_file::trusted_config(&meta, false) {
            return Err(invalid());
        }
        Ok((
            private_file::file_identity(&meta).ok_or_else(invalid)?,
            meta.modified()?,
            meta.len(),
        ))
    };
    let before = stamp()?;
    let signed_in = identity(home, &config, bin, timeout)?;
    let mut logout = command(bin, &validate(home, &config)?);
    if !signed_in.email.eq_ignore_ascii_case(confirmed) || stamp()? != before {
        return Err(Error::other(CHANGED));
    }
    logout
        .envs(crate::proxy::client().map_err(Error::other)?)
        .args(["--no-server", "logout"]);
    if !crate::native_output::read(logout, timeout, 4096)
        .map_err(|e| check_error(e, "sign-out from the private folder"))?
        .0
        .success()
    {
        return Err(Error::other(
            "Antigravity couldn't sign out of the private folder.",
        ));
    }
    prepare(home, &config, bin, false, timeout)
}

/// Ask the client again at enrollment, even if the calling terminal already saw an address.
pub fn identity(
    home: &Path,
    config: &Path,
    bin: &str,
    timeout: Duration,
) -> io::Result<AgyProfile> {
    let status = supported(home, config, bin, timeout)?;
    let email = crate::import::agy_status(status, timeout)?
        .ok_or_else(|| Error::new(ErrorKind::PermissionDenied, CHANGED))?;
    Ok(AgyProfile {
        email: email.to_ascii_lowercase(),
        version: VERSION.into(),
    })
}

/// Every use verifies the folder, the installed client, and the sign-in before executing.
pub fn verified_command_in(
    home: &Path,
    account: &AccountRecord,
    bin: &str,
    timeout: Duration,
) -> io::Result<Command> {
    let expected = account.agy_profile().ok_or_else(invalid)?;
    let config = Path::new(account.config_dir.as_deref().ok_or_else(invalid)?);
    let status = supported(home, config, bin, timeout)?;
    let email = crate::import::agy_status(status, timeout)?;
    if expected.version != VERSION
        || !email.is_some_and(|email| email.eq_ignore_ascii_case(&expected.email))
    {
        return Err(Error::new(ErrorKind::PermissionDenied, CHANGED));
    }
    let dir = validate(home, config)?;
    let mut cmd = command(bin, &dir);
    cmd.arg("--no-server");
    Ok(cmd)
}

/// The per-login folder of a verified local registration. A different host
/// cannot supply a folder for this machine, even under a matching name.
pub fn local_config(home: &Path, account: &AccountRecord) -> io::Result<PathBuf> {
    let host = crate::host_identity::load_host_id(home).ok_or_else(invalid)?;
    if !is_here(account, &host) {
        return Err(invalid());
    }
    let config = Path::new(account.config_dir.as_deref().ok_or_else(invalid)?);
    validate(home, config)?;
    Ok(config.to_owned())
}

pub fn is_here(account: &AccountRecord, host: &vapor_proto::HostId) -> bool {
    account.host_id.as_ref() == Some(host)
        && account.pinned_host.as_ref() == Some(host)
        && account.agy_profile().is_some()
}

pub(crate) fn launch(
    account: &AccountRecord,
    spec: &mut vapor_core::SpawnSpec,
    timeout: Duration,
) -> Result<(), String> {
    if spec.argv.iter().any(|arg| conflicts(arg)) {
        return Err("A private Antigravity login needs its own server and settings. Remove the conflicting option.".into());
    }
    let home = vapor_os::paths::local_client_home().ok_or("Set HOME first.")?;
    local_config(&home, account).map_err(|e| e.to_string())?;
    let program =
        crate::installation::executable(&spec.program).ok_or("Vapor couldn't find Antigravity.")?;
    spec.program = program
        .to_str()
        .ok_or("Check the path to Antigravity.")?
        .to_owned();
    let command =
        verified_command_in(&home, account, &spec.program, timeout).map_err(|e| e.to_string())?;
    for (name, value) in command.get_envs() {
        if let (Some(name), Some(value)) = (name.to_str(), value.and_then(|v| v.to_str())) {
            spec.env.retain(|(key, _)| key != name);
            spec.env.push((name.to_owned(), value.to_owned()));
        }
    }
    spec.argv.insert(0, "--no-server".to_owned());
    Ok(())
}

fn conflicts(arg: &str) -> bool {
    let Some(flag) = arg.strip_prefix('-') else {
        return false;
    };
    let (name, value) = flag
        .trim_start_matches('-')
        .split_once('=')
        .map_or((flag.trim_start_matches('-'), None), |(name, value)| {
            (name, Some(value))
        });
    match name {
        "server" | "settings" | "app-data-dir" | "gemini-dir" | "remote-agent" => true,
        "no-server" => value.is_some_and(|v| v != "true"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [usage.actions] A timeout is neither a signed-out client nor a usable login.
    #[test]
    fn private_agy_timeouts_name_the_check_that_failed() {
        let home = tempfile::tempdir().unwrap();
        let config = create(home.path()).unwrap();
        let version = identity(home.path(), &config, "/bin/echo", Duration::ZERO).unwrap_err();
        let status = crate::import::antigravity_email_at("/bin/echo", home.path(), Duration::ZERO)
            .unwrap_err();
        for (error, check) in [(version, "--version"), (status, "login --status")] {
            assert_eq!(error.kind(), ErrorKind::TimedOut);
            assert!(error.to_string().contains(check), "{error}");
        }
    }

    #[test]
    fn private_agy_home_refuses_aliases_and_locations_outside_the_profile_tree() {
        let home = tempfile::tempdir().unwrap();
        let config = create(home.path()).unwrap();
        let name = folder(&config).unwrap();
        assert_eq!(resolve(home.path(), name).unwrap(), config);
        assert_eq!(
            private_file::is_private(&validate(home.path(), &config).unwrap().metadata().unwrap()),
            Some(true)
        );
        for bad in [
            "",
            "..",
            ".",
            "mail@example.org",
            "/tmp",
            &format!("../agy/{name}"),
            &format!("{name}/"),
        ] {
            assert!(resolve(home.path(), bad).is_err());
        }
        let other = tempfile::tempdir().unwrap();
        let foreign = create(other.path()).unwrap();
        assert!(validate(home.path(), &foreign).is_err());
        let target = config.with_file_name("elsewhere");
        std::fs::rename(&config, &target).unwrap();
        private_file::link(&target, &config).unwrap();
        assert!(validate(home.path(), &config).is_err());
    }

    #[test]
    fn private_agy_rejects_flags_that_can_select_a_different_account() {
        for arg in [
            "--settings",
            "--server",
            "-server",
            "--no-server=false",
            "--settings={}",
            "--remote-agent",
        ] {
            assert!(conflicts(arg), "{arg}");
        }
        for arg in [
            "--no-server",
            "--model",
            "--prompt-interactive=--server",
            "server",
        ] {
            assert!(!conflicts(arg), "{arg}");
        }
    }

    #[test]
    fn private_agy_rejects_provider_overrides() {
        let home = tempfile::tempdir().unwrap();
        let config = create(home.path()).unwrap();
        let settings = config.join("settings.json");
        for raw in [
            r#"{"modelProvider":"gemini"}"#,
            r#"{"customModelsConfig":[]}"#,
            "garbage",
        ] {
            std::fs::write(&settings, raw).unwrap();
            assert!(validate(home.path(), &config).is_err());
        }
        std::fs::write(settings, r#"{"theme":"dark"}"#).unwrap();
        assert!(validate(home.path(), &config).is_ok());
    }
}
