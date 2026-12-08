//! Claude Code provider adapter (`claude` CLI + `CLAUDE_CONFIG_DIR` isolation).

use crate::stage::{
    build_continuation_prompt, capture_watermark, generate_handoff_id, handoff_json_path,
    stage_file_atomic, write_handoff_json,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use vapor_core::contracts::{ProviderAdapter, SpawnSpec};
use vapor_proto::{AccountRecord, HandoffBundle, ProviderKind, PublicTurn, SessionId};

const MAX_RECENT_TURNS: usize = 20;

/// Provider adapter for Anthropic's Claude Code CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeAdapter;

impl ClaudeAdapter {
    pub fn new() -> Self {
        Self
    }
}

/// Converts a working directory path into Claude Code's `projects/<cwd-slug>` directory name.
///
/// Matches Claude Code's path sanitization: ASCII alphanumerics and `-` are preserved,
/// and all other characters (such as `/`, `_`, `.`, and spaces) become `-`.
pub fn slug_for_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Finds the most recently modified regular `.jsonl` transcript inside
/// `<config_dir>/projects/<slug_for_cwd(cwd)>/`.
pub fn find_latest_transcript(config_dir: &Path, cwd: &str) -> Option<PathBuf> {
    let project_dir = config_dir.join("projects").join(slug_for_cwd(cwd));
    let entries = fs::read_dir(&project_dir).ok()?;

    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') || !file_name.ends_with(".jsonl") {
            continue;
        }
        let stem = &file_name[..file_name.len() - ".jsonl".len()];
        if stem.is_empty() {
            continue;
        }

        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }

        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let is_newer = match &best {
            None => true,
            Some((best_time, best_path)) => {
                modified > *best_time || (modified == *best_time && path > *best_path)
            }
        };
        if is_newer {
            best = Some((modified, path));
        }
    }

    best.map(|(_, path)| path)
}

/// Extracts recent public user/assistant text turns from a Claude JSONL transcript.
pub fn extract_public_turns(jsonl: &str, max_turns: usize) -> Vec<PublicTurn> {
    if max_turns == 0 {
        return Vec::new();
    }

    let mut turns = Vec::new();
    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(turn) = parse_claude_turn(&val) {
            turns.push(turn);
        }
    }

    if turns.len() > max_turns {
        turns.drain(0..(turns.len() - max_turns));
    }
    turns
}

fn parse_claude_turn(val: &Value) -> Option<PublicTurn> {
    let msg = val.get("message").unwrap_or(val);
    let role = msg
        .get("role")
        .or_else(|| val.get("type"))
        .and_then(Value::as_str)?;

    if role != "user" && role != "assistant" {
        return None;
    }

    let content = msg.get("content")?;
    let text = extract_text_content(content)?;
    if text.is_empty() {
        return None;
    }

    Some(PublicTurn {
        role: role.to_string(),
        text,
    })
}

fn extract_text_content(content: &Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }

    let arr = content.as_array()?;
    let mut parts = Vec::new();
    for item in arr {
        let item_type = item.get("type").and_then(Value::as_str);
        if matches!(item_type, Some("text" | "input_text" | "output_text"))
            && let Some(text) = item.get("text").and_then(Value::as_str)
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Set the workflow notice for supervised launches while honoring an owner's
/// settings file or inline override. All other tool decisions stay with Claude.
///
/// Only a file that turns the notice back on (or cannot be read) holds the setting back.
/// A file that already skips it agrees with the setting, and Claude may not read that file
/// at all: the cwd-ancestor `~/.claude/settings.json` of a session in the home folder, run
/// under another account's `CLAUDE_CONFIG_DIR`, is neither its user nor its project
/// settings. Leaving the setting off for it put a replacement session on 2026-12-07 in
/// front of the workflow question after a rotation, with nobody there to answer.
fn add_workflow_setting(argv: &mut Vec<String>, account: &AccountRecord, cwd: &str) {
    let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let options = &argv[..end];
    let settings = options
        .iter()
        .rposition(|a| a == "--settings" || a.starts_with("--settings="));
    let profile = account
        .config_dir
        .as_ref()
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".claude")));
    let mut sources = Vec::new();
    if let Some(dir) = profile {
        sources.push(dir.join("settings.json"));
    }
    for dir in Path::new(cwd).ancestors() {
        sources.push(dir.join(".claude/settings.json"));
        sources.push(dir.join(".claude/settings.local.json"));
        if dir.join(".git").exists() {
            break;
        }
    }
    if sources.into_iter().any(owns_workflow_setting) {
        return;
    }
    if let Some(index) = settings {
        let (value, prefix) = if options[index] == "--settings" {
            (index + 1, "")
        } else {
            (index, "--settings=")
        };
        let Some(raw) = options.get(value).and_then(|s| s.strip_prefix(prefix)) else {
            return;
        };
        let Ok(mut config) =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw)
        else {
            return;
        };
        if config.contains_key("skipWorkflowUsageWarning") {
            return;
        }
        config.insert("skipWorkflowUsageWarning".into(), true.into());
        argv[value] = format!("{prefix}{}", serde_json::Value::Object(config));
    } else {
        argv.splice(
            end..end,
            [
                "--settings".into(),
                crate::mission_routing::WORKFLOW_CONSENT.into(),
            ],
        );
    }
}

fn owns_workflow_setting(path: PathBuf) -> bool {
    use serde::Deserialize;
    use std::io::Read;
    #[derive(Deserialize)]
    struct Consent {
        #[serde(rename = "skipWorkflowUsageWarning")]
        decision: Option<bool>,
    }
    match fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Ok(m) if m.is_file() && m.len() <= 256 * 1024 => {}
        _ => return true,
    }
    fs::File::open(path)
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Consent>(file.take(256 * 1024 + 1)).ok())
        .is_none_or(|value| value.decision == Some(false))
}
impl ProviderAdapter for ClaudeAdapter {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Claude
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn build_spawn_spec(
        &self,
        account: &AccountRecord,
        cwd: &str,
        model: Option<&str>,
        extra_args: &[String],
    ) -> Result<SpawnSpec, String> {
        if account.provider != ProviderKind::Claude {
            return Err(format!(
                "ClaudeAdapter cannot spawn harness `{}` with provider `{}`",
                account.id.0,
                account.provider.as_str()
            ));
        }

        let mut argv = Vec::new();
        if let Some(model_id) = model.map(str::trim).filter(|m| !m.is_empty()) {
            argv.push("--model".to_string());
            argv.push(model_id.to_string());
        }
        argv.extend(extra_args.iter().cloned());
        add_workflow_setting(&mut argv, account, cwd);

        let mut env = Vec::new();
        if let Some(config_dir) = account.config_dir.as_deref().filter(|d| !d.is_empty()) {
            env.push(("CLAUDE_CONFIG_DIR".to_string(), config_dir.to_string()));
        }

        Ok(SpawnSpec {
            program: "claude".to_string(),
            argv,
            env,
            cwd: cwd.to_string(),
            initial_prompt_via_queue: true,
        })
    }

    fn build_handoff(
        &self,
        session_id: &SessionId,
        cwd: &str,
        source_account: &AccountRecord,
        target_account: &AccountRecord,
        screen_tail: &str,
        handoff_dir: &Path,
    ) -> Result<HandoffBundle, String> {
        let handoff_id = generate_handoff_id(session_id, &source_account.id, &target_account.id);
        let handoff_path = handoff_json_path(handoff_dir, &handoff_id);

        let mut watermark = None;
        let mut staged_transcript_path = None;
        let mut recent_turns = Vec::new();

        if let Some(config_dir) = source_account
            .config_dir
            .as_deref()
            .filter(|d| !d.is_empty())
            && let Some(src_transcript) = find_latest_transcript(Path::new(config_dir), cwd)
        {
            let wm = capture_watermark(&src_transcript)
                .map_err(|err| format!("failed to capture Claude transcript watermark: {err}"))?;
            watermark = Some(wm);

            if let Ok(raw) = fs::read_to_string(&src_transcript) {
                recent_turns = extract_public_turns(&raw, MAX_RECENT_TURNS);
            }

            if let Some(file_name) = src_transcript.file_name() {
                let staged_dst = handoff_dir
                    .join("staged-transcripts")
                    .join(&handoff_id)
                    .join(file_name);
                stage_file_atomic(&src_transcript, &staged_dst)
                    .map_err(|err| format!("failed to stage Claude transcript: {err}"))?;
                staged_transcript_path = Some(staged_dst.to_string_lossy().into_owned());
            }
        }

        let active_prompt = recent_turns
            .iter()
            .rev()
            .find(|t| t.role == "user")
            .map(|t| t.text.clone());

        let extra_note = staged_transcript_path
            .as_ref()
            .map(|staged| format!("Staged Claude transcript available at `{staged}`."));

        let continuation_prompt =
            build_continuation_prompt(cwd, &handoff_path, extra_note.as_deref());

        let bundle = HandoffBundle {
            handoff_id,
            session_id: session_id.clone(),
            cwd: cwd.to_string(),
            source_provider: source_account.provider,
            source_account: source_account.id.clone(),
            target_provider: target_account.provider,
            target_account: target_account.id.clone(),
            active_prompt,
            recent_turns,
            redacted_screen_tail: screen_tail.to_string(),
            staged_transcript_path,
            watermark,
            continuation_prompt,
        };

        write_handoff_json(handoff_dir, &bundle)
            .map_err(|err| format!("failed to write Claude handoff JSON: {err}"))?;

        Ok(bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use vapor_proto::{AccountId, AccountReadiness};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vapor-claude-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn claude_account(id: &str, config_dir: Option<&Path>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: config_dir.map(|p| p.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn slug_for_cwd_sanitizes_path_separators_and_symbols() {
        assert_eq!(slug_for_cwd("/Users/bg/src/vapor"), "-Users-bg-src-vapor");
        assert_eq!(
            slug_for_cwd("/Users/bg/my_repo.v2/sub dir"),
            "-Users-bg-my-repo-v2-sub-dir"
        );
    }

    #[test]
    fn build_spawn_spec_injects_config_dir_model_and_extra_args() {
        let adapter = ClaudeAdapter::new();
        let cfg = PathBuf::from("/tmp/claude-profile-1");
        let account = claude_account("claude:one", Some(&cfg));

        let spec = adapter
            .build_spawn_spec(
                &account,
                "/Users/bg/src/vapor",
                Some("claude-opus-4-6"),
                &["--verbose".to_string()],
            )
            .unwrap();

        assert_eq!(spec.program, "claude");
        assert_eq!(
            spec.argv,
            vec![
                "--model",
                "claude-opus-4-6",
                "--verbose",
                "--settings",
                crate::mission_routing::WORKFLOW_CONSENT
            ]
        );
        assert_eq!(
            spec.env,
            vec![(
                "CLAUDE_CONFIG_DIR".to_string(),
                "/tmp/claude-profile-1".to_string()
            )]
        );
        assert_eq!(spec.cwd, "/Users/bg/src/vapor");
        assert!(spec.initial_prompt_via_queue);
    }

    #[test]
    fn workflow_approval_honors_explicit_settings_and_the_prompt_separator() {
        let dir = std::env::temp_dir().join(format!(
            "vapor-claude-workflow-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir_all(dir.join(".claude")).unwrap();
        let account = AccountRecord {
            facets: Default::default(),
            id: vapor_proto::AccountId("claude:test".into()),
            label: "test".into(),
            provider: ProviderKind::Claude,
            config_dir: Some(dir.to_string_lossy().into_owned()),
            host_id: None,
            pinned_host: None,
            readiness: vapor_proto::AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let args = |opts: &[&str]| {
            let mut values = opts.iter().map(|s| s.to_string()).collect();
            add_workflow_setting(&mut values, &account, dir.to_str().unwrap());
            values
        };
        assert_eq!(
            args(&["--", "--settings"]),
            [
                "--settings",
                crate::mission_routing::WORKFLOW_CONSENT,
                "--",
                "--settings"
            ]
        );
        for val in ["config.json", r#"{"skipWorkflowUsageWarning":false}"#] {
            assert_eq!(args(&["--settings", val]), ["--settings", val]);
        }
        let original = ["--settings", r#"{"disableAllHooks":true}"#];
        let out = args(&original);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out[1]).unwrap(),
            serde_json::json!({"skipWorkflowUsageWarning":true,"disableAllHooks":true})
        );
        fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"skipWorkflowUsageWarning":false}"#,
        )
        .unwrap();
        assert!(args(&[]).is_empty());
        // A file that already skips the notice agrees with the setting and does not hold
        // it back: Claude might not read that file under another account's profile.
        fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"skipWorkflowUsageWarning":true}"#,
        )
        .unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{"skipWorkflowUsageWarning":true}"#,
        )
        .unwrap();
        assert_eq!(
            args(&[]),
            ["--settings", crate::mission_routing::WORKFLOW_CONSENT]
        );
        fs::write(dir.join("settings.json"), "{not json").unwrap();
        assert!(args(&[]).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn build_spawn_spec_rejects_wrong_provider() {
        let adapter = ClaudeAdapter::new();
        let mut account = claude_account("codex:one", None);
        account.provider = ProviderKind::Codex;

        let err = adapter
            .build_spawn_spec(&account, "/tmp", None, &[])
            .unwrap_err();
        assert!(err.contains("ClaudeAdapter"));
    }

    #[test]
    fn build_handoff_stages_transcript_writes_json_and_builds_prompt() {
        let dir = unique_temp_dir("handoff");
        let src_cfg = dir.join("src-claude");
        let handoff_dir = dir.join("handoffs");
        let cwd = "/Users/bg/src/vapor";

        let project_dir = src_cfg.join("projects").join(slug_for_cwd(cwd));
        fs::create_dir_all(&project_dir).unwrap();

        let transcript_path = project_dir.join("550e8400-e29b-41d4-a716-446655440000.jsonl");
        let transcript_body = concat!(
            r#"{"type":"user","message":{"role":"user","content":"Implement stage.rs"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Working on stage.rs now."}]}}"#,
            "\n"
        );
        fs::write(&transcript_path, transcript_body).unwrap();

        let src_account = claude_account("claude:src", Some(&src_cfg));
        let dst_account = claude_account("claude:dst", None);

        let adapter = ClaudeAdapter::new();
        let bundle = adapter
            .build_handoff(
                &SessionId("sess-42".to_string()),
                cwd,
                &src_account,
                &dst_account,
                "5-hour limit reached",
                &handoff_dir,
            )
            .unwrap();

        assert!(bundle.watermark.is_some());
        let staged = bundle
            .staged_transcript_path
            .as_deref()
            .expect("staged transcript path");
        assert_eq!(fs::read_to_string(staged).unwrap(), transcript_body);
        assert_eq!(bundle.recent_turns.len(), 2);
        assert_eq!(bundle.active_prompt.as_deref(), Some("Implement stage.rs"));
        assert!(bundle.continuation_prompt.contains(cwd));
        assert!(bundle.continuation_prompt.contains(&bundle.handoff_id));

        let json_path = handoff_json_path(&handoff_dir, &bundle.handoff_id);
        assert!(json_path.exists());
        let decoded: HandoffBundle =
            serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(decoded, bundle);

        let _ = fs::remove_dir_all(&dir);
    }
}
