// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ephemeral native approval hooks for Antigravity (`PreToolUse`) and Claude Code
//! (`PermissionRequest`).
//!
//! Instead of relying exclusively on terminal screen scraping for clients that expose
//! structured hook contracts, Vapor wires a session-scoped hook invoking
//! `vapor approve-hook --provider <kind>` which asks the local `vapord` daemon to
//! evaluate the exact, untruncated tool call with its warm mid-tier judge.
//!
//! Nothing is written into the project directory or the user's client config files:
//! - **Antigravity:** `--add-dir` pointing at a Vapor-owned directory under
//!   `~/.local/state/vapor/hooks/agy/<hash>/` containing `.agents/hooks.json`.
//! - **Claude Code:** merged into the ephemeral `--settings` JSON argument on launch
//!   (leaving `~/.claude/settings.json` and project `.claude/settings.json` untouched).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use vapor_core::SpawnSpec;
use vapor_proto::ProviderKind;

/// Matcher for Antigravity `PreToolUse` tools that can prompt for permission.
/// Read-only search/file-view tools stay out of the matcher so they add zero hook overhead.
pub const AGY_HOOK_MATCHER: &str = "run_command|write_to_file|replace_file_content|multi_replace_file_content|write_file|edit_file|mcp_.*|browser_.*";

/// Hook name key inside Antigravity's `.agents/hooks.json`.
const AGY_HOOK_NAME: &str = "vapor-approve";

/// Timeout in seconds for hook execution (covers remote judge fallback budget).
const HOOK_TIMEOUT_SECS: u64 = 65;

/// Directory marker segment inside Vapor's state folder so `launch_options` can
/// recognize the ephemeral hook `--add-dir` argument.
const AGY_HOOK_DIR_MARKER: &str = "/.local/state/vapor/hooks/agy/";

/// What [`apply`] did to a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Added,
    Merged,
    Skipped(&'static str),
}

/// Shell-quote an executable path for POSIX `sh -c` hook execution.
fn shell_quote(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return path.to_owned();
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('\'');
    for ch in path.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn hook_command(vapor_exe: &Path, provider: ProviderKind) -> String {
    format!(
        "{} approve-hook --provider {}",
        shell_quote(&vapor_exe.to_string_lossy()),
        provider.as_str()
    )
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn options_end(argv: &[String]) -> usize {
    argv.iter().position(|a| a == "--").unwrap_or(argv.len())
}

fn materialize_agy_hook_dir(home: &Path, command: &str) -> std::io::Result<PathBuf> {
    let payload = json!({
        AGY_HOOK_NAME: {
            "PreToolUse": [
                {
                    "matcher": AGY_HOOK_MATCHER,
                    "hooks": [
                        {
                            "type": "command",
                            "command": command,
                            "timeout": HOOK_TIMEOUT_SECS
                        }
                    ]
                }
            ]
        }
    })
    .to_string();
    let tag = format!("{:016x}", fnv1a64(payload.as_bytes()));
    let root = home
        .join(".local")
        .join("state")
        .join("vapor")
        .join("hooks")
        .join("agy")
        .join(tag);
    let agents_dir = root.join(".agents");
    vapor_os::private_file::create_dir(&agents_dir, true)?;
    let hooks_path = agents_dir.join("hooks.json");
    if std::fs::read_to_string(&hooks_path).ok().as_deref() != Some(payload.as_str()) {
        let tmp = agents_dir.join(format!(".hooks.json.{}", std::process::id()));
        std::fs::write(&tmp, payload.as_bytes())?;
        std::fs::rename(&tmp, &hooks_path)?;
    }
    Ok(root)
}

fn claude_hook_entry(command: &str) -> Value {
    json!({
        "matcher": ".*",
        "hooks": [
            {
                "type": "command",
                "command": command,
                "timeout": HOOK_TIMEOUT_SECS
            }
        ]
    })
}

/// Wire the ephemeral native approval hook into `spec` for supported clients
/// (`Antigravity` and `Claude`). Does nothing for `Codex` or wrapped launcher scripts.
pub fn apply(
    kind: ProviderKind,
    spec: &mut SpawnSpec,
    vapor_exe: &Path,
    home: Option<&Path>,
) -> Applied {
    let expected = match kind {
        ProviderKind::Claude => "claude",
        ProviderKind::Antigravity => "agy",
        ProviderKind::Codex => return Applied::Skipped("Codex uses TUI approval review"),
    };
    if Path::new(&spec.program).file_name() != Some(std::ffi::OsStr::new(expected)) {
        return Applied::Skipped("the launch does not run the client directly");
    }
    let command = hook_command(vapor_exe, kind);
    let end = options_end(&spec.argv);
    match kind {
        ProviderKind::Antigravity => {
            let Some(home) = home else {
                return Applied::Skipped("there is no home folder for the hook config");
            };
            let Ok(dir) = materialize_agy_hook_dir(home, &command) else {
                return Applied::Skipped("the hook folder could not be written");
            };
            let dir_str = dir.to_string_lossy().into_owned();
            // Avoid adding duplicate --add-dir entries for the same hook folder.
            if spec.argv[..end]
                .windows(2)
                .any(|w| w[0] == "--add-dir" && w[1] == dir_str)
            {
                return Applied::Skipped("hook folder already attached");
            }
            spec.argv.splice(0..0, ["--add-dir".to_owned(), dir_str]);
            Applied::Added
        }
        ProviderKind::Claude => {
            let options = &spec.argv[..end];
            let existing = options
                .iter()
                .rposition(|a| a == "--settings" || a.starts_with("--settings="));
            let entry = claude_hook_entry(&command);
            if let Some(index) = existing {
                let (value_idx, prefix) = if options[index] == "--settings" {
                    (index + 1, "")
                } else {
                    (index, "--settings=")
                };
                let Some(raw) = options.get(value_idx).and_then(|s| s.strip_prefix(prefix)) else {
                    return Applied::Skipped("incomplete --settings argument");
                };
                let Ok(mut obj) = serde_json::from_str::<Map<String, Value>>(raw) else {
                    // `--settings` may be a file path rather than inline JSON; leave untouched.
                    return Applied::Skipped("--settings is not inline JSON");
                };
                if obj
                    .get("disableAllHooks")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return Applied::Skipped("hooks disabled by --settings");
                }
                let hooks_val = obj
                    .entry("hooks".to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                let Some(hooks_obj) = hooks_val.as_object_mut() else {
                    return Applied::Skipped("hooks field in --settings is not an object");
                };
                if hooks_obj.contains_key("PermissionRequest") {
                    return Applied::Skipped("PermissionRequest hook already set in --settings");
                }
                hooks_obj.insert("PermissionRequest".to_owned(), Value::Array(vec![entry]));
                spec.argv[value_idx] = format!("{prefix}{}", Value::Object(obj));
                Applied::Merged
            } else {
                let settings = json!({
                    "hooks": {
                        "PermissionRequest": [entry]
                    }
                })
                .to_string();
                spec.argv
                    .splice(end..end, ["--settings".to_owned(), settings]);
                Applied::Added
            }
        }
        ProviderKind::Codex => Applied::Skipped("Codex uses TUI approval review"),
    }
}

/// Returns whether a `--settings` JSON string contains only Vapor's own injected
/// `PermissionRequest` hook (and optionally `skipWorkflowUsageWarning: true`), so
/// fuel metering does not treat the ephemeral approval hook as a custom user flag.
pub fn is_vapor_claude_settings(raw: &str) -> bool {
    let Ok(obj) = serde_json::from_str::<Map<String, Value>>(raw) else {
        return false;
    };
    let mut saw_vapor_hook = false;
    for (k, v) in &obj {
        match k.as_str() {
            "skipWorkflowUsageWarning" if v == &Value::Bool(true) => {}
            "hooks" => {
                let Some(hooks_obj) = v.as_object() else {
                    return false;
                };
                if hooks_obj.len() != 1 {
                    return false;
                }
                let Some(arr) = hooks_obj.get("PermissionRequest").and_then(Value::as_array) else {
                    return false;
                };
                if arr.len() != 1 {
                    return false;
                }
                let cmd = arr[0]
                    .get("hooks")
                    .and_then(Value::as_array)
                    .and_then(|h| h.first())
                    .and_then(|h| h.get("command"))
                    .and_then(Value::as_str);
                if cmd.is_some_and(|c| c.contains("approve-hook --provider claude")) {
                    saw_vapor_hook = true;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    saw_vapor_hook
}

/// Returns whether a `--add-dir` value points at Vapor's own ephemeral Antigravity
/// approval-hook directory.
pub fn is_vapor_agy_hook_dir(dir: &str) -> bool {
    let normalized = dir.replace('\\', "/");
    normalized.contains(AGY_HOOK_DIR_MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(program: &str, argv: &[&str]) -> SpawnSpec {
        SpawnSpec {
            program: program.into(),
            argv: argv.iter().map(|s| (*s).to_owned()).collect(),
            env: Vec::new(),
            cwd: "/work/app".into(),
            initial_prompt_via_queue: false,
        }
    }

    #[test]
    fn claude_merges_permission_request_hook_preserving_workflow_setting() {
        let mut s = spec(
            "/usr/local/bin/claude",
            &[
                "--settings",
                crate::mission_routing::WORKFLOW_CONSENT,
                "--model",
                "opus",
            ],
        );
        let applied = apply(
            ProviderKind::Claude,
            &mut s,
            Path::new("/usr/local/bin/vapor"),
            None,
        );
        assert_eq!(applied, Applied::Merged);
        assert_eq!(s.argv[0], "--settings");
        assert!(is_vapor_claude_settings(&s.argv[1]), "{}", s.argv[1]);
        let parsed: Value = serde_json::from_str(&s.argv[1]).unwrap();
        assert_eq!(parsed["skipWorkflowUsageWarning"], Value::Bool(true));
        assert_eq!(
            parsed["hooks"]["PermissionRequest"][0]["hooks"][0]["command"],
            Value::String("/usr/local/bin/vapor approve-hook --provider claude".into())
        );
    }

    #[test]
    fn claude_respects_disable_all_hooks_and_existing_permission_request() {
        let mut disabled = spec("claude", &["--settings", r#"{"disableAllHooks":true}"#]);
        assert!(matches!(
            apply(
                ProviderKind::Claude,
                &mut disabled,
                Path::new("vapor"),
                None
            ),
            Applied::Skipped(_)
        ));

        let mut custom = spec(
            "claude",
            &["--settings", r#"{"hooks":{"PermissionRequest":[]}}"#],
        );
        assert!(matches!(
            apply(ProviderKind::Claude, &mut custom, Path::new("vapor"), None),
            Applied::Skipped(_)
        ));
    }

    #[test]
    fn antigravity_materializes_ephemeral_hook_dir_and_attaches_add_dir() {
        let tmp = crate::claude_usage::PrivateTempDir::create().unwrap();
        let mut s = spec("/usr/local/bin/agy", &["--mode", "auto"]);
        let applied = apply(
            ProviderKind::Antigravity,
            &mut s,
            Path::new("/path with space/vapor"),
            Some(tmp.path()),
        );
        assert_eq!(applied, Applied::Added);
        assert_eq!(s.argv[0], "--add-dir");
        assert!(is_vapor_agy_hook_dir(&s.argv[1]), "{}", s.argv[1]);
        let hooks_file = PathBuf::from(&s.argv[1]).join(".agents").join("hooks.json");
        let text = std::fs::read_to_string(&hooks_file).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed[AGY_HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"],
            Value::String("'/path with space/vapor' approve-hook --provider antigravity".into())
        );
    }
}
