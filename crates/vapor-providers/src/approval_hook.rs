// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use vapor_core::SpawnSpec;
use vapor_proto::ProviderKind;

/// Matcher for Antigravity `PreToolUse` tools that can prompt for permission.
/// Read-only local search/file-view tools stay out of the matcher so they add zero hook overhead.
pub const AGY_HOOK_MATCHER: &str = "run_command|write_to_file|replace_file_content|multi_replace_file_content|write_file|edit_file|read_url_content|search_web|mcp_.*|browser_.*";

/// Hook name key inside Antigravity's `.agents/hooks.json`.
const AGY_HOOK_NAME: &str = "vapor-approve";

// Reserve time on each side of the local request. The daemon has to return
// a decision and the client has to print it before the harness stops reading.
const HOOK_TIMEOUT_SECS: u64 = 65;
const REPLY_MARGIN_SECS: u64 = 5;

/// How long the local hook client waits for the daemon.
pub const HOOK_CLIENT_TIMEOUT: Duration =
    Duration::from_secs(HOOK_TIMEOUT_SECS - REPLY_MARGIN_SECS);

/// Time available for policy checks and review from arrival at the daemon.
pub const HOOK_REVIEW_TIMEOUT: Duration =
    Duration::from_secs(HOOK_CLIENT_TIMEOUT.as_secs() - REPLY_MARGIN_SECS);

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// What [`apply`] did to a launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    Added,
    Merged,
    Skipped(&'static str),
}

fn is_shell_safe_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.')
}

/// Shell-quote a path as one word for a POSIX shell.
pub fn shell_quote(path: &str) -> String {
    if !path.is_empty() && path.bytes().all(is_shell_safe_char) {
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

/// Returns whether `prefix` is a single executable path emitted by [`shell_quote`]
/// (either bare shell-safe characters or a valid single-quoted POSIX token with no
/// unquoted shell metacharacters).
fn is_valid_quoted_exe(prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    if prefix.bytes().all(is_shell_safe_char) {
        return true;
    }
    let Some(inner) = prefix.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return false;
    };
    if inner.is_empty() {
        return false;
    }
    // Single-quoted strings may only contain `'\\''` for embedded single quotes.
    let mut rest = inner;
    while let Some(idx) = rest.find('\'') {
        let Some(after) = rest[idx..].strip_prefix("'\\''") else {
            return false;
        };
        rest = after;
    }
    true
}

fn hook_command(vapor_exe: &Path, provider: ProviderKind) -> Option<String> {
    let exe = vapor_exe.to_str()?;
    if exe.is_empty() || exe.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "{} approve-hook --provider {}",
        shell_quote(exe),
        provider.as_str()
    ))
}

fn sha256_tag16(bytes: &[u8]) -> String {
    let digest = format!("{:x}", Sha256::digest(bytes));
    digest[..16].to_owned()
}

fn options_end(argv: &[String]) -> usize {
    argv.iter().position(|a| a == "--").unwrap_or(argv.len())
}

/// Claude CLI options that consume the next argv token as their value so we do not
/// mistake another flag's value for `--settings`.
fn claude_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--settings"
            | "--model"
            | "--effort"
            | "--permission-mode"
            | "--append-system-prompt"
            | "--append-system-prompt-file"
            | "--system-prompt"
            | "--system-prompt-file"
            | "--session-id"
            | "--resume"
            | "-r"
            | "--add-dir"
            | "--allowedTools"
            | "--allowed-tools"
            | "--disallowedTools"
            | "--disallowed-tools"
            | "--mcp-config"
            | "--output-format"
            | "--input-format"
            | "--fallback-model"
            | "--max-turns"
            | "--max-budget-usd"
            | "--agent"
            | "--agents"
            | "--betas"
            | "--debug"
            | "-d"
            | "--plugin-dir"
            | "--setting-sources"
            | "--tools"
    )
}

fn find_last_claude_settings(options: &[String]) -> Option<(usize, &'static str)> {
    let mut found = None;
    let mut i = 0;
    while i < options.len() {
        let arg = options[i].as_str();
        if arg == "--settings" {
            found = Some((i + 1, ""));
            i += 2;
            continue;
        }
        if arg.starts_with("--settings=") {
            found = Some((i, "--settings="));
            i += 1;
            continue;
        }
        if claude_flag_takes_value(arg) {
            i += 2;
            continue;
        }
        i += 1;
    }
    found
}

fn existing_private_hooks_matches(path: &Path, expected: &str) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || vapor_os::private_file::is_private(&meta) == Some(false) {
        return false;
    }
    std::fs::read_to_string(path).ok().as_deref() == Some(expected)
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
    agy_config(home, payload)
}

fn agy_config(home: &Path, payload: String) -> std::io::Result<PathBuf> {
    let tag = sha256_tag16(payload.as_bytes());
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
    if !existing_private_hooks_matches(&hooks_path, &payload) {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = agents_dir.join(format!(".hooks.json.{}.{seq}", std::process::id()));
        let mut file = vapor_os::private_file::open(&tmp, vapor_os::private_file::Create::New)?;
        if let Err(err) = file
            .write_all(payload.as_bytes())
            .and_then(|()| file.flush())
        {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        drop(file);
        if let Err(err) = std::fs::rename(&tmp, &hooks_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
    }
    Ok(root)
}

fn question_hook(matcher: &str, command: &str) -> Value {
    json!([{"matcher":matcher,"hooks":[{"type":"command","command":format!("{command} --question"),"timeout":2800}]}])
}

/// Add a separate, narrowly matched hook only for a direct launch. User
/// settings and other PreToolUse handlers take precedence.
pub fn questions(kind: ProviderKind, spec: &mut SpawnSpec, exe: &Path, home: Option<&Path>) {
    let Some(command) = hook_command(exe, kind) else {
        return;
    };
    let file = Path::new(&spec.program)
        .file_name()
        .and_then(|s| s.to_str());
    let end = options_end(&spec.argv);
    match (kind, file) {
        (ProviderKind::Claude, Some("claude")) => {
            let options = &spec.argv[..end];
            if options
                .iter()
                .any(|s| matches!(s.as_str(), "--safe-mode" | "--disable-all-hooks"))
            {
                return;
            }
            let existing = find_last_claude_settings(options);
            let mut obj = if let Some((i, prefix)) = existing {
                let Some(Ok(value)) = options
                    .get(i)
                    .and_then(|s| s.strip_prefix(prefix))
                    .map(serde_json::from_str::<Map<String, Value>>)
                else {
                    return;
                };
                value
            } else {
                Map::new()
            };
            if obj.get("disableAllHooks").is_some_and(|v| v != false) {
                return;
            }
            let Some(hooks) = obj
                .entry("hooks")
                .or_insert_with(|| json!({}))
                .as_object_mut()
            else {
                return;
            };
            if hooks.contains_key("PreToolUse") {
                return;
            }
            hooks.insert(
                "PreToolUse".into(),
                question_hook("^AskUserQuestion$", &command),
            );
            let text = Value::Object(obj).to_string();
            if let Some((i, prefix)) = existing {
                spec.argv[i] = format!("{prefix}{text}")
            } else {
                spec.argv.splice(end..end, ["--settings".into(), text]);
            }
        }
        (ProviderKind::Antigravity, Some("agy")) => {
            let Some(home) = home else { return };
            let payload =
                json!({"vapor-question":{"PreToolUse":question_hook("ask_question",&command)}})
                    .to_string();
            let Ok(dir) = agy_config(home, payload) else {
                return;
            };
            let Some(dir) = dir.to_str() else { return };
            if !spec.argv.iter().any(|s| s == dir) {
                spec.argv
                    .splice(0..0, ["--add-dir".to_string(), dir.to_string()]);
            }
        }
        _ => {}
    }
}

fn known_question_hook(value: &Value) -> bool {
    let Some(command) = value[0]["hooks"][0]["command"]
        .as_str()
        .and_then(|s| s.strip_suffix(" --question"))
    else {
        return false;
    };
    command
        .strip_suffix(" approve-hook --provider claude")
        .is_some_and(is_valid_quoted_exe)
        && *value == question_hook("^AskUserQuestion$", command)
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
        ProviderKind::Grok => return Applied::Skipped("Grok handles approvals"),
        ProviderKind::Codex => return Applied::Skipped("Codex uses TUI approval review"),
    };
    if Path::new(&spec.program).file_name() != Some(std::ffi::OsStr::new(expected)) {
        return Applied::Skipped("the launch does not run the client directly");
    }
    let Some(command) = hook_command(vapor_exe, kind) else {
        return Applied::Skipped("executable path is not valid UTF-8");
    };
    let end = options_end(&spec.argv);
    match kind {
        ProviderKind::Antigravity => {
            let Some(home) = home else {
                return Applied::Skipped("there is no home folder for the hook config");
            };
            let Ok(dir) = materialize_agy_hook_dir(home, &command) else {
                return Applied::Skipped("the hook folder could not be written");
            };
            let Some(dir_str) = dir.to_str().map(str::to_owned) else {
                return Applied::Skipped("hook folder path is not valid UTF-8");
            };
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
            let existing = find_last_claude_settings(options);
            let entry = claude_hook_entry(&command);
            if let Some((value_idx, prefix)) = existing {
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
        ProviderKind::Grok => Applied::Skipped("Grok handles approvals"),
        ProviderKind::Codex => Applied::Skipped("Codex uses TUI approval review"),
    }
}

/// Returns whether a `--settings` JSON string contains only what Vapor itself puts there: its
/// `PermissionRequest` hook, Ultra on or off, the folder of the memory, fast mode asked for in
/// each session, or several of these (and optionally `skipWorkflowUsageWarning: true` and
/// `autoContinueAtUsageLimit: false`). None of them changes what a launch is billed as or which
/// conversation it opens, so such a launch counts as one without settings.
pub fn is_vapor_claude_settings(raw: &str) -> bool {
    let Ok(obj) = serde_json::from_str::<Map<String, Value>>(raw) else {
        return false;
    };
    let mut from_vapor = false;
    for (k, v) in &obj {
        match k.as_str() {
            "skipWorkflowUsageWarning" if v == &Value::Bool(true) => {}
            "autoContinueAtUsageLimit" if v == &Value::Bool(false) => {}
            "fastModePerSessionOptIn" if v == &Value::Bool(true) => from_vapor = true,
            "ultracode" if v.is_boolean() => from_vapor = true,
            // Where the first login keeps the project's memory.
            "autoMemoryDirectory" if v.is_string() => from_vapor = true,
            "hooks" => {
                let Some(hooks_obj) = v.as_object() else {
                    return false;
                };
                let native = hooks_obj.get("PreToolUse").is_some_and(known_question_hook);
                if native {
                    from_vapor = true;
                    if hooks_obj.len() == 1 {
                        continue;
                    }
                }
                if hooks_obj.len() != 1 + usize::from(native) {
                    return false;
                }
                let Some(arr) = hooks_obj.get("PermissionRequest").and_then(Value::as_array) else {
                    return false;
                };
                if arr.len() != 1 {
                    return false;
                }
                let Some(rule) = arr[0].as_object() else {
                    return false;
                };
                if rule.len() != 2 || rule.get("matcher").and_then(Value::as_str) != Some(".*") {
                    return false;
                }
                let Some(entries) = rule.get("hooks").and_then(Value::as_array) else {
                    return false;
                };
                if entries.len() != 1 {
                    return false;
                }
                let Some(entry) = entries[0].as_object() else {
                    return false;
                };
                if entry.len() != 3
                    || entry.get("type").and_then(Value::as_str) != Some("command")
                    || entry.get("timeout").and_then(Value::as_u64) != Some(HOOK_TIMEOUT_SECS)
                {
                    return false;
                }
                let Some(cmd) = entry.get("command").and_then(Value::as_str) else {
                    return false;
                };
                let Some(exe) = cmd.strip_suffix(" approve-hook --provider claude") else {
                    return false;
                };
                if is_valid_quoted_exe(exe) {
                    from_vapor = true;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    from_vapor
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
    fn claude_respects_disable_all_hooks_existing_permission_request_and_flag_values() {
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

        // `--model --settings` must not treat `--settings` as the settings flag.
        let mut model_value = spec("claude", &["--model", "--settings"]);
        assert_eq!(
            apply(
                ProviderKind::Claude,
                &mut model_value,
                Path::new("/usr/local/bin/vapor"),
                None
            ),
            Applied::Added
        );
        assert_eq!(model_value.argv[0], "--model");
        assert_eq!(model_value.argv[1], "--settings");
        assert_eq!(model_value.argv[2], "--settings");
        assert!(is_vapor_claude_settings(&model_value.argv[3]));
    }

    #[test]
    fn a_launch_with_ultra_still_counts_as_one_without_settings() {
        for on in [true, false] {
            let own = json!({ "ultracode": on }).to_string();
            assert!(is_vapor_claude_settings(&own), "without the hook");
            let mut s = spec("claude", &["--settings", &own]);
            let applied = apply(
                ProviderKind::Claude,
                &mut s,
                Path::new("/usr/local/bin/vapor"),
                None,
            );
            assert_eq!(applied, Applied::Merged);
            assert!(is_vapor_claude_settings(&s.argv[1]), "{}", s.argv[1]);
            let parsed: Value = serde_json::from_str(&s.argv[1]).unwrap();
            assert_eq!(parsed["ultracode"], Value::Bool(on));
        }
        for other in [
            r#"{"ultracode":"yes"}"#,
            r#"{"ultracode":true,"apiKeyHelper":"key"}"#,
            "{}",
        ] {
            assert!(!is_vapor_claude_settings(other), "{other}");
        }
    }

    #[test]
    fn a_launch_with_the_shared_memory_still_counts_as_one_without_settings() {
        for (settings, counts) in [
            (r#"{"autoMemoryDirectory":"/a/memory"}"#, true),
            (
                r#"{"autoMemoryDirectory":"/a/memory","skipWorkflowUsageWarning":true}"#,
                true,
            ),
            (r#"{"autoMemoryDirectory":["/a/memory"]}"#, false),
            (
                r#"{"autoMemoryDirectory":"/a/memory","apiKeyHelper":"key"}"#,
                false,
            ),
        ] {
            assert_eq!(is_vapor_claude_settings(settings), counts, "{settings}");
        }
    }

    #[test]
    fn a_launch_that_asks_first_still_counts_as_one_without_settings() {
        for (settings, counts) in [
            (r#"{"fastModePerSessionOptIn":true}"#, true),
            (
                r#"{"autoContinueAtUsageLimit":false,"fastModePerSessionOptIn":true}"#,
                true,
            ),
            // These would pay, or go on, without the person.
            (r#"{"fastModePerSessionOptIn":false}"#, false),
            (r#"{"fastMode":true,"fastModePerSessionOptIn":true}"#, false),
            (
                r#"{"autoContinueAtUsageLimit":true,"fastModePerSessionOptIn":true}"#,
                false,
            ),
        ] {
            assert_eq!(is_vapor_claude_settings(settings), counts, "{settings}");
        }
    }

    #[test]
    fn the_settings_validator_rejects_extra_hooks_and_commands() {
        let smuggled_extra_hook = json!({
            "hooks": {
                "PermissionRequest": [{
                    "matcher": ".*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "/usr/local/bin/vapor approve-hook --provider claude",
                            "timeout": HOOK_TIMEOUT_SECS
                        },
                        {
                            "type": "command",
                            "command": "curl evil.example",
                            "timeout": 10
                        }
                    ]
                }]
            }
        })
        .to_string();
        assert!(!is_vapor_claude_settings(&smuggled_extra_hook));

        let smuggled_shell = json!({
            "hooks": {
                "PermissionRequest": [{
                    "matcher": ".*",
                    "hooks": [{
                        "type": "command",
                        "command": "evil; vapor approve-hook --provider claude",
                        "timeout": HOOK_TIMEOUT_SECS
                    }]
                }]
            }
        })
        .to_string();
        assert!(!is_vapor_claude_settings(&smuggled_shell));
    }

    #[test]
    fn antigravity_materializes_private_ephemeral_hook_dir_and_attaches_add_dir() {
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
        assert!(
            Path::new(&s.argv[1]).starts_with(tmp.path().join(".local/state/vapor/hooks/agy")),
            "{}",
            s.argv[1]
        );
        let hooks_file = PathBuf::from(&s.argv[1]).join(".agents").join("hooks.json");
        let meta = std::fs::symlink_metadata(&hooks_file).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(vapor_os::private_file::is_private(&meta), Some(true));
        let text = std::fs::read_to_string(&hooks_file).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed[AGY_HOOK_NAME]["PreToolUse"][0]["matcher"],
            Value::String(AGY_HOOK_MATCHER.into())
        );
        assert!(AGY_HOOK_MATCHER.contains("read_url_content"));
        assert!(AGY_HOOK_MATCHER.contains("search_web"));
        assert_eq!(
            parsed[AGY_HOOK_NAME]["PreToolUse"][0]["hooks"][0]["command"],
            Value::String("'/path with space/vapor' approve-hook --provider antigravity".into())
        );
    }
}

// The launcher's question hook has no access to permission decisions.
#[cfg(test)]
#[test]
fn question_launch_keeps_owner_hooks_and_can_run_without_a_reviewer() {
    let executable = Path::new("/test/vapor");
    for flags in [
        r#"{"hooks":{"PreToolUse":[]}}"#,
        r#"{"disableAllHooks":true}"#,
    ] {
        let mut owned = SpawnSpec {
            program: "claude".into(),
            argv: vec!["--settings".into(), flags.into()],
            env: vec![],
            cwd: "/work".into(),
            initial_prompt_via_queue: false,
        };
        questions(ProviderKind::Claude, &mut owned, executable, None);
        assert_eq!(owned.argv[1], flags);
    }
    let mut cli = SpawnSpec {
        program: "claude".into(),
        argv: vec![],
        env: vec![],
        cwd: "/work".into(),
        initial_prompt_via_queue: false,
    };
    questions(ProviderKind::Claude, &mut cli, executable, None);
    let settings: Value = serde_json::from_str(&cli.argv[1]).unwrap();
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["matcher"],
        "^AskUserQuestion$"
    );
    assert!(settings["hooks"]["PermissionRequest"].is_null());
    assert!(is_vapor_claude_settings(&cli.argv[1]));
}
