// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Run one native conversation on the connection its owner selected.
//! Only the child receives the credential. Never print or serialize its Command.

mod validation;
pub use validation::validate;

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use vapor_os::private_file;
use vapor_proto::connection::{Connection, Source};
use vapor_proto::{ProviderKind, is_conversation_id};

// Rebuilding the environment also removes arbitrary names used by other connections.
const SESSION_ENV: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TERM_PROGRAM",
    "COLORTERM",
    "NO_COLOR",
    "DO_NOT_TRACK",
    "SHELL",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TZ",
];
const CODEX_KEY: &str = "VAPOR_CODEX_API_KEY";
const FOLDER: &str = "Vapor couldn't open the private session folder. Check permissions and links under ~/.config/vapor/connections.";
const ADC: &str = "Set --credential-env to a variable naming an absolute ADC file, or set up Application Default Credentials with gcloud.";

/// A connection can have concurrent sessions in the same project. Each session uses
/// its own transcript directory so another child cannot supply its resume ID.
pub fn client_home(home: &Path, c: &Connection, space: &str) -> PathBuf {
    home.join(".config/vapor/connections")
        .join(&c.id)
        .join(c.profile.as_deref().unwrap_or("default"))
        .join(space)
        .join(match c.source.provider() {
            ProviderKind::Codex => ".codex",
            ProviderKind::Claude => ".claude",
            ProviderKind::Antigravity => ".gemini/antigravity-cli",
        })
}

/// Resolve only a validated private session. No client runs and no credential
/// is needed to reconcile a wrapper that died before reporting its native ID.
pub fn saved_conversation(
    home: &Path,
    connection: &Connection,
    space: &str,
    cwd: &str,
) -> Option<String> {
    if !home.is_absolute() || !is_conversation_id(space) {
        return None;
    }
    validate(connection).ok()?;
    let profile = client_home(home, connection, space);
    prepare(home, &profile, true).ok()?;
    crate::conversation::pinned_conversation(connection.source.provider(), &profile, cwd, space)
}

pub fn command(
    home: &Path,
    cwd: &Path,
    connection: &Connection,
    space: &str,
    prompt: Option<&str>,
    resume: Option<&str>,
) -> Result<Command, String> {
    build(home, cwd, connection, space, prompt, resume, |name| {
        std::env::var_os(name)
    })
}

fn build(
    home: &Path,
    cwd: &Path,
    c: &Connection,
    space: &str,
    prompt: Option<&str>,
    resume: Option<&str>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<Command, String> {
    validate(c)?;
    if !is_conversation_id(space)
        || resume.is_some_and(|id| !is_conversation_id(id) || prompt.is_some())
    {
        return Err(
            "Choose a saved conversation to resume, or start a new session with a prompt.".into(),
        );
    }
    if !home.is_absolute() || !cwd.is_absolute() || !cwd.is_dir() {
        return Err("Choose an accessible home and project folder.".into());
    }
    let provider = c.source.provider();
    let (name, binary) = match provider {
        ProviderKind::Codex => ("codex", "VAPOR_CODEX_BIN"),
        ProviderKind::Claude => ("claude", "VAPOR_CLAUDE_BIN"),
        ProviderKind::Antigravity => ("agy", "VAPOR_AGY_BIN"),
    };
    let program = match var(binary) {
        Some(path) if Path::new(&path).is_absolute() => path,
        Some(_) => return Err(format!("Use an absolute path for {binary}.")),
        None => name.into(),
    };
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).env_clear().env("HOME", home);
    for &key in SESSION_ENV {
        if let Some(value) = var(key) {
            if key == "PATH" {
                // A relative entry would let the launch folder supply the client.
                let dirs = std::env::split_paths(&value).filter(|p| p.is_absolute());
                let path = std::env::join_paths(dirs)
                    .ok()
                    .filter(|p| !p.is_empty())
                    .ok_or("Set PATH to absolute folders for your client.")?;
                cmd.env(key, path);
            } else {
                cmd.env(key, value);
            }
        }
    }
    let profile = client_home(home, c, space);
    let credential = match c.credential_env.as_deref() {
        Some(name) => {
            let value = var(name)
                .filter(|v| {
                    v.to_str()
                        .is_some_and(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                })
                .ok_or_else(|| format!("Set {name} in the environment that starts Vapor."))?;
            Some(value)
        }
        None => None,
    };
    if matches!(c.source, Source::Vertex | Source::AgyAdc) {
        // Let the native client consume the file. Never inspect the key or infer a payer.
        let file = credential
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config/gcloud/application_default_credentials.json"));
        if !file.is_absolute() || !file.is_file() {
            return Err(ADC.into());
        }
        cmd.env("GOOGLE_APPLICATION_CREDENTIALS", file);
    } else if let Some(value) = credential {
        let key = match c.source {
            Source::CodexApi | Source::CodexProvider => CODEX_KEY,
            Source::ClaudeApi | Source::ClaudeGateway => "ANTHROPIC_API_KEY",
            Source::Foundry => "ANTHROPIC_FOUNDRY_API_KEY",
            Source::AgyGemini => "GEMINI_API_KEY",
            _ => return Err("Remove --credential-env for this source.".into()),
        };
        cmd.env(key, value);
    }
    prepare(home, &profile, resume.is_some()).map_err(|_| FOLDER)?;
    cmd.args(["--model", &c.model]);
    match provider {
        ProviderKind::Codex => codex(&mut cmd, c, &profile, cwd, resume)?,
        ProviderKind::Claude => claude(&mut cmd, c, &profile, space, resume),
        ProviderKind::Antigravity => agy(&mut cmd, c, &profile, resume)?,
    }
    if let Some(prompt) = prompt {
        cmd.args(crate::adapter_for(provider).first_prompt_args(prompt));
    }
    Ok(cmd)
}

fn prepare(home: &Path, profile: &Path, resume: bool) -> io::Result<()> {
    let mut folder = home.to_owned();
    for (index, part) in profile
        .strip_prefix(home)
        .map_err(|_| io::ErrorKind::InvalidInput)?
        .iter()
        .enumerate()
    {
        folder.push(part);
        if !resume {
            private_file::create_dir(&folder, true)?;
        }
        let meta = folder.symlink_metadata()?;
        if !meta.is_dir()
            || !private_file::trusted_config(&meta, false)
            || index >= 2 && private_file::is_private(&meta) != Some(true)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

fn codex(
    cmd: &mut Command,
    c: &Connection,
    profile: &Path,
    cwd: &Path,
    resume: Option<&str>,
) -> Result<(), String> {
    for file in ["auth.json", ".env"] {
        if !matches!(profile.join(file).symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err("Codex found another credential source in the session folder. Review auth.json and .env before resuming.".into());
        }
    }
    const CONFLICT: &str = "Codex settings could change this connection. Review config.toml in the session, project, and system folders.";
    // Codex merges tables across configuration layers, even for command-line overrides.
    // A second definition can add headers, a token command, or a different model catalog.
    let cwd = cwd.canonicalize().map_err(|_| CONFLICT)?;
    for folder in crate::primer::codex_config_folders(
        Some(profile.to_str().ok_or(FOLDER)?),
        None,
        cwd.to_str().ok_or(CONFLICT)?,
    ) {
        if let Some(input) = read_config(&folder.join("config.toml")).map_err(|_| CONFLICT)? {
            let settings = toml_edit::Document::parse(input).map_err(|_| CONFLICT)?;
            if settings.iter().any(|(key, _)| {
                matches!(
                    key,
                    "model_provider"
                        | "model_providers"
                        | "profile"
                        | "profiles"
                        | "openai_base_url"
                        | "chatgpt_base_url"
                        | "forced_login_method"
                        | "sqlite_home"
                        | "shell_environment_policy"
                        | "project_root_markers"
                        | "model_catalog_json"
                )
            }) {
                return Err(CONFLICT.into());
            }
        }
    }
    let id = c.provider.as_deref().unwrap_or("vapor-api");
    let endpoint = c.endpoint.as_deref().unwrap_or("https://api.openai.com/v1");
    // IDs and base URLs use the ASCII subset accepted by validation. The credential
    // reference here belongs to this child, regardless of its name in the parent.
    let table = format!(
        r#"model_providers={{{id}={{name="{id}",base_url="{endpoint}",env_key="{CODEX_KEY}",wire_api="responses",requires_openai_auth=false}}}}"#
    );
    cmd.env("CODEX_HOME", profile)
        .args(["--no-daemon", "--strict-config"])
        .args(crate::codex::NO_UPDATE_QUESTION)
        .args(["-c", crate::mode::PERSON])
        .args(["-c", r#"cli_auth_credentials_store="file""#])
        .args([
            "-c",
            &format!(r#"shell_environment_policy.exclude=["{CODEX_KEY}"]"#),
        ])
        .args(["-c", &format!(r#"model_provider="{id}""#)])
        .args(["-c", &table]);
    if let Some(id) = resume {
        cmd.args(["resume", id]);
    }
    Ok(())
}

fn claude(cmd: &mut Command, c: &Connection, profile: &Path, space: &str, resume: Option<&str>) {
    // Bare mode skips subscription credentials but reads settings unless excluded.
    cmd.env("CLAUDE_CONFIG_DIR", profile)
        .env("CLAUDE_CODE_DISABLE_MODEL_ACCESS_FALLBACK", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1")
        .args([
            "--bare",
            "--setting-sources",
            "",
            "--permission-mode",
            "manual",
        ]);
    match resume {
        Some(id) => cmd.args(["--resume", id]),
        None => cmd.args(["--session-id", space]),
    };
    match c.source {
        Source::ClaudeGateway => {
            cmd.env("ANTHROPIC_BASE_URL", c.endpoint.as_deref().unwrap());
        }
        Source::Bedrock => {
            cmd.env("CLAUDE_CODE_USE_BEDROCK", "1")
                .env("AWS_REGION", c.location.as_deref().unwrap())
                .env("AWS_PROFILE", c.cloud_profile.as_deref().unwrap())
                .env("AWS_EC2_METADATA_DISABLED", "true")
                .env("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true");
        }
        Source::Vertex => {
            cmd.env("CLAUDE_CODE_USE_VERTEX", "1")
                .env("CLOUD_ML_REGION", c.location.as_deref().unwrap())
                .env("ANTHROPIC_VERTEX_PROJECT_ID", c.project.as_deref().unwrap());
        }
        Source::Foundry => {
            cmd.env("CLAUDE_CODE_USE_FOUNDRY", "1")
                .env("ANTHROPIC_FOUNDRY_RESOURCE", c.project.as_deref().unwrap());
        }
        _ => {}
    }
}

fn agy(
    cmd: &mut Command,
    c: &Connection,
    profile: &Path,
    resume: Option<&str>,
) -> Result<(), String> {
    const GEMINI: &str = r#"{"modelProvider":"gemini"}"#;
    const CONFLICT: &str =
        "Antigravity settings select another provider. Review settings.json in the session folder.";
    let root = profile.parent().and_then(Path::parent).ok_or(FOLDER)?;
    cmd.env("HOME", root)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("AGY_CLI_HIDE_ACCOUNT_INFO", "true")
        .arg("--no-server");
    // The embedded server reads settings.json during startup. Keep its choice and
    // the session override identical. Never replace a file on return.
    let path = profile.join("settings.json");
    let gemini = c.source == Source::AgyGemini;
    if let Some(input) = read_config(&path).map_err(|_| CONFLICT)? {
        let settings = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&input)
            .map_err(|_| CONFLICT)?;
        let expected = if gemini { "gemini" } else { "" };
        if settings
            .get("modelProvider")
            .map_or(Some(""), |v| v.as_str())
            != Some(expected)
            || settings.contains_key("customModelsConfig")
        {
            return Err(CONFLICT.into());
        }
    } else if gemini {
        let mut file = private_file::open(&path, private_file::Create::New).map_err(|_| FOLDER)?;
        file.write_all(GEMINI.as_bytes()).map_err(|_| FOLDER)?;
    }
    if gemini {
        cmd.args(["--settings", GEMINI]);
    } else {
        cmd.env("AGY_ADC_AUTH", "true")
            .env("GOOGLE_CLOUD_QUOTA_PROJECT", c.project.as_deref().unwrap())
            .env("GOOGLE_CLOUD_LOCATION", c.location.as_deref().unwrap());
    }
    if let Some(id) = resume {
        cmd.args(["--conversation", id]);
    }
    Ok(())
}

pub(crate) fn read_config(path: &Path) -> io::Result<Option<String>> {
    const MAX: u64 = 1024 * 1024;
    let file = match private_file::open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut input = String::new();
    if file.take(MAX + 1).read_to_string(&mut input)? > MAX as usize {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(input))
}

#[cfg(test)]
mod tests;
