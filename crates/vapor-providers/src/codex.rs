// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! OpenAI Codex CLI provider adapter (`codex` CLI + `CODEX_HOME` isolation).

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
const MAX_WALK_DEPTH: usize = 6;

/// Provider adapter for OpenAI's Codex CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexAdapter;

impl CodexAdapter {
    pub fn new() -> Self {
        Self
    }
}

/// Scans a Codex rollout JSONL transcript and returns the latest refusal message, if any.
///
/// Recognizes Responses API refusal content items (`{"type":"refusal","refusal":"..."}`),
/// wrapped `response_item` / `message` payloads, direct refusal objects, and error/event
/// records carrying refusal or policy-violation codes.
pub fn parse_rollout_latest_refusal(jsonl: &str) -> Option<String> {
    let mut latest: Option<String> = None;

    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(refusal) = extract_refusal_from_value(&val) {
            latest = Some(refusal);
        }
    }

    latest
}

fn extract_refusal_from_value(val: &Value) -> Option<String> {
    // Unwrap `payload` when present (Codex rollout `response_item` / `event_msg` envelope).
    let target = val.get("payload").unwrap_or(val);

    // 1. Direct `"refusal": "..."` string field on the object or payload.
    if let Some(s) = target.get("refusal").and_then(Value::as_str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    // 2. Object whose own `type == "refusal"`.
    if target.get("type").and_then(Value::as_str) == Some("refusal") {
        for key in ["refusal", "text", "message", "reason"] {
            if let Some(s) = target.get(key).and_then(Value::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    // 3. Message `content` array containing a `{"type": "refusal", ...}` item.
    if let Some(content) = target.get("content").and_then(Value::as_array) {
        let mut found = None;
        for item in content {
            if item.get("type").and_then(Value::as_str) == Some("refusal") {
                for key in ["refusal", "text", "message"] {
                    if let Some(s) = item.get(key).and_then(Value::as_str) {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            found = Some(trimmed.to_string());
                            break;
                        }
                    }
                }
            }
        }
        if found.is_some() {
            return found;
        }
    }

    // 4. Error / abort event explicitly tagged as a refusal or policy/content filter.
    let obj_type = target.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(obj_type, "error" | "turn_aborted" | "response.failed") {
        let code_or_reason = target
            .get("code")
            .or_else(|| target.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if code_or_reason.contains("refusal")
            || code_or_reason.contains("policy")
            || code_or_reason.contains("content_filter")
        {
            for key in ["message", "reason", "code"] {
                if let Some(s) = target.get(key).and_then(Value::as_str) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }

    None
}

/// Extracts public user/assistant conversation turns from a Codex rollout JSONL transcript.
///
/// Omits developer/system instructions, reasoning traces, and tool calls.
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

        if let Some(turn) = parse_codex_turn(&val) {
            turns.push(turn);
        }
    }

    if turns.len() > max_turns {
        turns.drain(0..(turns.len() - max_turns));
    }
    turns
}

fn parse_codex_turn(val: &Value) -> Option<PublicTurn> {
    let target = val.get("payload").unwrap_or(val);
    let item_type = target.get("type").and_then(Value::as_str);

    // Handle Codex `event_msg` user/agent message records.
    if item_type == Some("user_message") {
        let text = target.get("message").and_then(Value::as_str)?.trim();
        return (!text.is_empty()).then(|| PublicTurn {
            role: "user".to_string(),
            text: text.to_string(),
        });
    }
    if item_type == Some("agent_message") {
        let text = target.get("message").and_then(Value::as_str)?.trim();
        return (!text.is_empty()).then(|| PublicTurn {
            role: "assistant".to_string(),
            text: text.to_string(),
        });
    }

    // Handle Responses API `message` records (`response_item` or top-level).
    let role = target.get("role").and_then(Value::as_str)?;
    if role != "user" && role != "assistant" {
        return None;
    }

    let content = target.get("content")?;
    let text = extract_text_content(content)?;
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

/// Finds the most recently modified primary `.jsonl` rollout file under `<codex_home>/sessions`,
/// excluding side-chat (`tui_side_chat`) and spawned subagent rollouts.
pub fn find_latest_rollout(codex_home: &Path) -> Option<PathBuf> {
    let sessions_dir = codex_home.join("sessions");
    let mut best_root: Option<(SystemTime, PathBuf)> = None;
    walk_rollouts(&sessions_dir, 0, &mut best_root);
    best_root.map(|(_, p)| p)
}

/// Finds the most recently modified primary `.jsonl` rollout file under `<codex_home>/sessions`
/// started in `cwd`, excluding side-chat (`tui_side_chat`), spawned subagent, and other-folder
/// rollouts.
///
/// When any rollout under `<codex_home>/sessions` carries a `session_meta` header, this never
/// falls back to an arbitrary latest rollout from another folder or secondary thread. Only
/// headerless rollouts (legacy fixtures without `session_meta`) are considered when no
/// `session_meta` rollout exists at all.
pub fn find_latest_rollout_for_cwd(codex_home: &Path, cwd: &str) -> Option<PathBuf> {
    let sessions_dir = codex_home.join("sessions");
    let mut best_matching: Option<(SystemTime, PathBuf)> = None;
    let mut best_headerless: Option<(SystemTime, PathBuf)> = None;
    let mut saw_session_meta = false;
    walk_rollouts_for_cwd(
        &sessions_dir,
        0,
        cwd,
        &mut best_matching,
        &mut best_headerless,
        &mut saw_session_meta,
    );
    if let Some((_, path)) = best_matching {
        Some(path)
    } else if !saw_session_meta {
        best_headerless.map(|(_, path)| path)
    } else {
        None
    }
}

fn is_newer_candidate(
    slot: &Option<(SystemTime, PathBuf)>,
    modified: SystemTime,
    path: &Path,
) -> bool {
    match slot {
        None => true,
        Some((best_time, best_path)) => {
            modified > *best_time || (modified == *best_time && path > best_path.as_path())
        }
    }
}

fn walk_rollouts(dir: &Path, depth: usize, best_root: &mut Option<(SystemTime, PathBuf)>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            walk_rollouts(&path, depth + 1, best_root);
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }

        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".jsonl") {
            continue;
        }

        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if is_newer_candidate(best_root, modified, &path)
            && !crate::conversation::is_secondary_codex_rollout(&path)
        {
            *best_root = Some((modified, path));
        }
    }
}

fn walk_rollouts_for_cwd(
    dir: &Path,
    depth: usize,
    cwd: &str,
    best_matching: &mut Option<(SystemTime, PathBuf)>,
    best_headerless: &mut Option<(SystemTime, PathBuf)>,
    saw_session_meta: &mut bool,
) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            walk_rollouts_for_cwd(
                &path,
                depth + 1,
                cwd,
                best_matching,
                best_headerless,
                saw_session_meta,
            );
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }

        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".jsonl") {
            continue;
        }

        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let could_beat_matching = is_newer_candidate(best_matching, modified, &path);
        let could_beat_headerless =
            !*saw_session_meta && is_newer_candidate(best_headerless, modified, &path);
        if !could_beat_matching && !could_beat_headerless {
            continue;
        }

        match crate::conversation::codex_rollout_matches_primary_cwd(&path, cwd) {
            Some(true) => {
                *saw_session_meta = true;
                if could_beat_matching {
                    *best_matching = Some((modified, path));
                }
            }
            Some(false) => {
                *saw_session_meta = true;
            }
            None => {
                if could_beat_headerless {
                    *best_headerless = Some((modified, path));
                }
            }
        }
    }
}

/// Builds a Codex handoff bundle, preferring `explicit_rollout` (such as the wrapped child's
/// verified open primary rollout on a managed seat without `config_dir`) before scanning
/// `source_account.config_dir` for primary rollouts matching `cwd`.
pub fn build_handoff_with_rollout(
    session_id: &SessionId,
    cwd: &str,
    source_account: &AccountRecord,
    target_account: &AccountRecord,
    screen_tail: &str,
    handoff_dir: &Path,
    explicit_rollout: Option<&Path>,
) -> Result<HandoffBundle, String> {
    let handoff_id = generate_handoff_id(session_id, &source_account.id, &target_account.id);
    let handoff_path = handoff_json_path(handoff_dir, &handoff_id);

    let mut watermark = None;
    let mut staged_transcript_path = None;
    let mut recent_turns = Vec::new();

    let resolved_rollout = explicit_rollout
        .filter(|path| {
            fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
                && crate::conversation::codex_rollout_matches_primary_cwd(path, cwd) != Some(false)
        })
        .map(Path::to_path_buf)
        .or_else(|| {
            source_account
                .config_dir
                .as_deref()
                .filter(|d| !d.is_empty())
                .and_then(|codex_home| find_latest_rollout_for_cwd(Path::new(codex_home), cwd))
        });

    let owner_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let source_is_managed = source_account
        .id
        .0
        .starts_with(crate::managed_codex::PREFIX)
        || resolved_rollout
            .as_deref()
            .is_some_and(|p| crate::managed_codex::owns_profile(&owner_home, p));

    if let Some(src_rollout) = resolved_rollout {
        // Never persist private Diocles profile paths inside the on-disk handoff JSON.
        if !source_is_managed {
            let wm = capture_watermark(&src_rollout)
                .map_err(|err| format!("failed to capture Codex rollout watermark: {err}"))?;
            watermark = Some(wm);
        }

        if let Ok(raw) = fs::read_to_string(&src_rollout) {
            recent_turns = extract_public_turns(&raw, MAX_RECENT_TURNS);
        }

        // Only expose/stage native Codex rollout transcript paths when the target is Codex.
        if target_account.provider == ProviderKind::Codex
            && let Some(file_name) = src_rollout.file_name()
        {
            let staged_dst = handoff_dir
                .join("staged-transcripts")
                .join(&handoff_id)
                .join(file_name);
            stage_file_atomic(&src_rollout, &staged_dst)
                .map_err(|err| format!("failed to stage Codex rollout: {err}"))?;
            staged_transcript_path = Some(staged_dst.to_string_lossy().into_owned());
        }
    }

    let active_prompt = recent_turns
        .iter()
        .rev()
        .find(|t| t.role == "user")
        .map(|t| t.text.clone());

    let extra_note = if let Some(staged) = &staged_transcript_path {
        Some(format!(
            "Staged Codex rollout available at {}.",
            vapor_core::typed_input::quote_path(staged)
        ))
    } else if target_account.provider != ProviderKind::Codex {
        Some(
            "Cross-provider handoff from Codex: public conversation turns are included in the handoff bundle."
                .to_string(),
        )
    } else {
        None
    };

    let continuation_prompt = build_continuation_prompt(cwd, &handoff_path, extra_note.as_deref());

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
        .map_err(|err| format!("failed to write Codex handoff JSON: {err}"))?;

    Ok(bundle)
}

impl ProviderAdapter for CodexAdapter {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Codex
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
        if account.provider != ProviderKind::Codex {
            return Err(format!(
                "CodexAdapter cannot spawn harness `{}` with provider `{}`",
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
        if account.id.0.starts_with(crate::managed_codex::PREFIX) {
            return crate::managed_codex::spawn_spec(account, cwd, argv);
        }
        let owner_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let effective = account
            .config_dir
            .as_ref()
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
            .unwrap_or_else(|| owner_home.join(".codex"));
        if crate::managed_codex::owns_profile(&owner_home, &effective) {
            return Err("A Diocles profile must use its registered work seat".into());
        }
        let mut env = Vec::new();
        if let Some(config_dir) = account.config_dir.as_deref().filter(|d| !d.is_empty()) {
            env.push(("CODEX_HOME".to_string(), config_dir.to_string()));
        }

        Ok(SpawnSpec {
            program: "codex".to_string(),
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
        build_handoff_with_rollout(
            session_id,
            cwd,
            source_account,
            target_account,
            screen_tail,
            handoff_dir,
            None,
        )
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
            "vapor-codex-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn account_for(provider: ProviderKind, id: &str, config_dir: Option<&Path>) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.to_string()),
            label: id.to_string(),
            provider,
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
    fn build_spawn_spec_injects_codex_home_and_model() {
        let adapter = CodexAdapter::new();
        let home = PathBuf::from("/tmp/codex-home-1");
        let account = account_for(ProviderKind::Codex, "codex:one", Some(&home));

        let spec = adapter
            .build_spawn_spec(
                &account,
                "/Users/dev/src/vapor",
                Some("gpt-5.4"),
                &["--full-auto".to_string()],
            )
            .unwrap();

        assert_eq!(spec.program, "codex");
        assert_eq!(spec.argv, vec!["--model", "gpt-5.4", "--full-auto"]);
        assert_eq!(
            spec.env,
            vec![("CODEX_HOME".to_string(), "/tmp/codex-home-1".to_string())]
        );
        assert_eq!(spec.cwd, "/Users/dev/src/vapor");
        assert!(spec.initial_prompt_via_queue);
    }

    #[test]
    fn parse_rollout_latest_refusal_finds_latest_and_ignores_normal_turns() {
        let normal = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}}"#,
            "\n"
        );
        assert_eq!(parse_rollout_latest_refusal(normal), None);

        let with_refusals = concat!(
            "not valid json\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"First refusal"}]}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"error","code":"policy_violation","message":"Second refusal"}}"#,
            "\n"
        );
        assert_eq!(
            parse_rollout_latest_refusal(with_refusals).as_deref(),
            Some("Second refusal")
        );
    }

    #[test]
    fn build_handoff_withholds_native_path_for_non_codex_target() {
        let dir = unique_temp_dir("cross-provider");
        let codex_home = dir.join("codex-home");
        let handoff_dir = dir.join("handoffs");
        let rollout_dir = codex_home
            .join("sessions")
            .join("2026")
            .join("12")
            .join("04");
        fs::create_dir_all(&rollout_dir).unwrap();

        let rollout_path = rollout_dir.join("rollout-2026-12-04.jsonl");
        let rollout_body = concat!(
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"internal system prompt"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Refactor the router"}]}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Inspecting router.rs"}]}}"#,
            "\n"
        );
        fs::write(&rollout_path, rollout_body).unwrap();

        let src = account_for(ProviderKind::Codex, "codex:src", Some(&codex_home));
        let claude_dst = account_for(ProviderKind::Claude, "claude:dst", None);
        let codex_dst = account_for(ProviderKind::Codex, "codex:dst", None);
        let adapter = CodexAdapter::new();

        // Non-Codex target: public turns exported, native transcript path withheld.
        let cross = adapter
            .build_handoff(
                &SessionId("sess-1".to_string()),
                "/Users/dev/src/vapor",
                &src,
                &claude_dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert!(cross.staged_transcript_path.is_none());
        assert!(cross.watermark.is_some());
        assert_eq!(cross.recent_turns.len(), 2);
        assert_eq!(cross.recent_turns[0].role, "user");
        assert_eq!(cross.recent_turns[0].text, "Refactor the router");
        assert_eq!(cross.recent_turns[1].role, "assistant");
        assert_eq!(cross.active_prompt.as_deref(), Some("Refactor the router"));
        assert!(handoff_json_path(&handoff_dir, &cross.handoff_id).exists());

        // Same-provider Codex target: native rollout transcript IS staged.
        let same = adapter
            .build_handoff(
                &SessionId("sess-1".to_string()),
                "/Users/dev/src/vapor",
                &src,
                &codex_dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        let staged = same
            .staged_transcript_path
            .as_deref()
            .expect("staged rollout path for Codex target");
        assert_eq!(fs::read_to_string(staged).unwrap(), rollout_body);

        // Managed Codex source seat without `config_dir`: stages public turns and rollout copy
        // without persisting the private profile path in `watermark`.
        let managed_src = account_for(
            ProviderKind::Codex,
            &format!("codex:managed:{}", "1".repeat(64)),
            None,
        );
        let managed_bundle = build_handoff_with_rollout(
            &SessionId("sess-managed".to_string()),
            "/Users/dev/src/vapor",
            &managed_src,
            &codex_dst,
            "usage limit hit",
            &handoff_dir,
            Some(&rollout_path),
        )
        .unwrap();
        assert_eq!(managed_bundle.recent_turns.len(), 2);
        assert!(managed_bundle.staged_transcript_path.is_some());
        assert!(
            managed_bundle.watermark.is_none(),
            "managed seat handoff JSON must not persist private profile watermark path"
        );
        let persisted =
            fs::read_to_string(handoff_json_path(&handoff_dir, &managed_bundle.handoff_id))
                .unwrap();
        assert!(
            !persisted.contains(&rollout_dir.to_string_lossy().into_owned()),
            "handoff JSON leaked source profile directory: {persisted}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_handoff_excludes_side_chat_subagent_and_other_cwd_rollouts() {
        let dir = unique_temp_dir("primary-handoff-filter");
        let codex_home = dir.join("codex-home");
        let handoff_dir = dir.join("handoffs");
        let rollout_dir = codex_home
            .join("sessions")
            .join("2026")
            .join("12")
            .join("12");
        fs::create_dir_all(&rollout_dir).unwrap();

        let now = SystemTime::now();
        let write_timed = |name: &str, body: &str, offset_secs: u64| {
            let path = rollout_dir.join(name);
            fs::write(&path, body).unwrap();
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(now + std::time::Duration::from_secs(offset_secs))
                .unwrap();
            path
        };

        let _primary = write_timed(
            "rollout-2026-12-12T00-00-00-01a26313.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"01a26313","cwd":"/Users/dev/src/vapor","source":"cli","thread_source":"user"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"primary release verification"}]}}"#,
                "\n"
            ),
            0,
        );
        let side_chat = write_timed(
            "rollout-2026-12-12T00-05-00-01a26484.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"01a26484","cwd":"/Users/dev/src/vapor","source":"cli","thread_source":"tui_side_chat","forked_from_id":"01a26313"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"side chat late completion"}]}}"#,
                "\n"
            ),
            30,
        );
        let _subagent = write_timed(
            "rollout-2026-12-12T00-06-00-01a2631f.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"01a2631f","cwd":"/Users/dev/src/vapor","source":{"subagent":{"thread_spawn":{"parent_thread_id":"01a26313"}}},"thread_source":"subagent"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"spawned helper task"}]}}"#,
                "\n"
            ),
            45,
        );
        let _other_cwd = write_timed(
            "rollout-2026-12-12T00-07-00-01a26999.jsonl",
            concat!(
                r#"{"type":"session_meta","payload":{"id":"01a26999","cwd":"/Users/dev/src/other-repo","source":"cli","thread_source":"user"}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"unrelated repo work"}]}}"#,
                "\n"
            ),
            60,
        );

        let src = account_for(ProviderKind::Codex, "codex:src", Some(&codex_home));
        let dst = account_for(ProviderKind::Codex, "codex:dst", None);
        let adapter = CodexAdapter::new();

        // Picks the primary rollout for `/Users/dev/src/vapor`, ignoring newer side-chat,
        // subagent, and other-folder rollouts.
        let bundle = adapter
            .build_handoff(
                &SessionId("sess-primary".to_string()),
                "/Users/dev/src/vapor",
                &src,
                &dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert_eq!(bundle.recent_turns.len(), 1);
        assert_eq!(bundle.recent_turns[0].text, "primary release verification");

        // Does not fall back to an arbitrary latest rollout when no primary rollout matches `cwd`.
        let missing = adapter
            .build_handoff(
                &SessionId("sess-missing".to_string()),
                "/Users/dev/src/no-rollout-here",
                &src,
                &dst,
                "usage limit hit",
                &handoff_dir,
            )
            .unwrap();
        assert!(missing.recent_turns.is_empty());
        assert!(missing.staged_transcript_path.is_none());

        // Even an explicit side-chat rollout is rejected in favor of the primary rollout.
        let explicit_rejected = build_handoff_with_rollout(
            &SessionId("sess-explicit-side-chat".to_string()),
            "/Users/dev/src/vapor",
            &src,
            &dst,
            "usage limit hit",
            &handoff_dir,
            Some(&side_chat),
        )
        .unwrap();
        assert_eq!(explicit_rejected.recent_turns.len(), 1);
        assert_eq!(
            explicit_rejected.recent_turns[0].text,
            "primary release verification"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
