// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor approve-hook`: native `PreToolUse` (Antigravity) and `PermissionRequest`
//! (Claude Code) hook runner.
//!
//! Reads the harness's structured JSON payload on stdin, asks the local `vapord`
//! daemon (`POST /v1/sessions/{VAPOR_SESSION_ID}/approve-hook`) to evaluate it via
//! safety floor + mid-tier judge (`opus` / `gemini-4-neon-low` / `gpt-6.2-sol`), and
//! prints the harness-native decision JSON to stdout.
//!
//! On any error or escalation the client goes on as it does without the hook:
//! - Claude Code `PermissionRequest`: emits nothing, so Claude's interactive prompt stays.
//! - Antigravity draws its own menu whatever the hook says, and the session's wrapper reviews
//!   that menu. When the person set it to run everything without asking (`always-proceed`), it
//!   draws none, and only `{"decision":"deny"}` stops a command. Vapor says that for what its
//!   fixed safety rules name, and `ask` changes nothing there.

use std::io::Read;

use serde_json::{Value, json};
use vapor_core::approval::MAX_REQUEST_CHARS;
use vapor_proto::{ApproveHookRequest, ProviderKind};
use vapor_providers::antigravity::never_asks;

use crate::VaporClient;

/// Maximum stdin payload read from the harness (1 MiB).
const MAX_STDIN_BYTES: u64 = 1024 * 1024;

fn parse_provider(args: &[String]) -> Option<ProviderKind> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--provider" {
            let val = iter.next()?;
            return match val.as_str() {
                "antigravity" | "agy" => Some(ProviderKind::Antigravity),
                "claude" => Some(ProviderKind::Claude),
                "codex" => Some(ProviderKind::Codex),
                _ => None,
            };
        }
        if let Some(val) = arg.strip_prefix("--provider=") {
            return match val {
                "antigravity" | "agy" => Some(ProviderKind::Antigravity),
                "claude" => Some(ProviderKind::Claude),
                "codex" => Some(ProviderKind::Codex),
                _ => None,
            };
        }
    }
    None
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Serializes tool arguments without silent truncation. Any payload exceeding
/// [`MAX_REQUEST_CHARS`] returns `None` so the caller fails safe to `"ask"` rather
/// than hiding trailing arguments from the safety floor or judge.
fn compact_json_summary(name: &str, value: &Value) -> Option<String> {
    let args = serde_json::to_string(value).ok()?;
    let summary = if args.is_empty() || args == "null" || args == "{}" {
        name.to_owned()
    } else {
        format!("{name}({args})")
    };
    (summary.chars().count() <= MAX_REQUEST_CHARS).then_some(summary)
}

fn extract_edit_path(args: &Value) -> Option<String> {
    [
        "Path",
        "TargetFile",
        "TargetPath",
        "file_path",
        "FilePath",
        "notebook_path",
        "path",
    ]
    .into_iter()
    .find_map(|key| non_empty_str(args.get(key)))
}

/// Extract a canonical [`ApproveHookRequest`] from Antigravity's `PreToolUse` JSON.
pub(crate) fn parse_antigravity_payload(payload: &Value) -> Option<ApproveHookRequest> {
    let tool = payload.get("toolCall")?;
    let name = tool.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let args = tool.get("args").unwrap_or(&Value::Null);
    let mut cwd = non_empty_str(payload.get("cwd"));
    let user_input = non_empty_str(payload.get("lastUserInput"));

    let (kind, summary, reason) = match name {
        "run_command" => {
            let cmd = non_empty_str(args.get("CommandLine").or_else(|| args.get("command")))?;
            if let Some(arg_cwd) = non_empty_str(args.get("Cwd").or_else(|| args.get("cwd"))) {
                cwd = Some(arg_cwd);
            }
            let summary_hint = non_empty_str(args.get("toolSummary"));
            ("command", cmd, summary_hint)
        }
        "write_file"
        | "write_to_file"
        | "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content" => {
            let path = extract_edit_path(args)?;
            ("edit", path, None)
        }
        "read_url_content" | "search_web" => {
            if let Some(target) = non_empty_str(
                args.get("Url")
                    .or_else(|| args.get("url"))
                    .or_else(|| args.get("query")),
            ) {
                ("fetch", target, None)
            } else {
                ("tool", compact_json_summary(name, args)?, None)
            }
        }
        _ => ("tool", compact_json_summary(name, args)?, None),
    };

    Some(ApproveHookRequest {
        provider: ProviderKind::Antigravity,
        tool_name: name.to_owned(),
        kind: kind.to_owned(),
        summary,
        cwd,
        reason,
        user_input,
        never_asks: false,
    })
}

/// Extract a canonical [`ApproveHookRequest`] from Claude Code's `PermissionRequest` JSON.
pub(crate) fn parse_claude_payload(payload: &Value) -> Option<ApproveHookRequest> {
    let name = payload.get("tool_name")?.as_str()?.trim();
    // In plan mode Claude Code asks before the first change of a file, and a yes writes it.
    // Only the person ends the plan. Its auto mode allows by itself what is routine, so what
    // it asks isn't.
    if name.is_empty()
        || payload
            .get("permission_mode")
            .is_some_and(|mode| mode == "plan" || mode == "auto")
    {
        return None;
    }
    let input = payload.get("tool_input").unwrap_or(&Value::Null);
    let cwd = non_empty_str(payload.get("cwd"));

    let (kind, summary, reason) = match name {
        "Bash" => {
            let cmd = non_empty_str(input.get("command"))?;
            let desc = non_empty_str(input.get("description"));
            ("command", cmd, desc)
        }
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let path = extract_edit_path(input)?;
            ("edit", path, None)
        }
        "WebFetch" | "WebSearch" => {
            if let Some(target) = non_empty_str(input.get("url").or_else(|| input.get("query"))) {
                ("fetch", target, None)
            } else {
                ("tool", compact_json_summary(name, input)?, None)
            }
        }
        _ => ("tool", compact_json_summary(name, input)?, None),
    };

    Some(ApproveHookRequest {
        provider: ProviderKind::Claude,
        tool_name: name.to_owned(),
        kind: kind.to_owned(),
        summary,
        cwd,
        reason,
        user_input: None,
        never_asks: false,
    })
}

/// Format the harness-specific stdout JSON for a verdict (`allow`, `ask`, or `deny`).
/// Returns `None` when the harness expects empty stdout to fall back to its interactive prompt.
pub(crate) fn format_hook_output(
    provider: ProviderKind,
    decision: &str,
    rationale: Option<&str>,
) -> Option<String> {
    match (provider, decision) {
        (ProviderKind::Antigravity, "allow") => Some(json!({ "decision": "allow" }).to_string()),
        (ProviderKind::Antigravity, _) => {
            let mut obj = serde_json::Map::new();
            let decision = if decision == "deny" { "deny" } else { "ask" };
            obj.insert("decision".into(), Value::String(decision.into()));
            if let Some(reason) = rationale.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("reason".into(), Value::String(reason.to_owned()));
            }
            Some(Value::Object(obj).to_string())
        }
        (ProviderKind::Claude, "allow") => Some(
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PermissionRequest",
                    "decision": {
                        "behavior": "allow"
                    }
                }
            })
            .to_string(),
        ),
        (ProviderKind::Claude | ProviderKind::Codex, _) => None,
    }
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    let Some(provider) = parse_provider(args) else {
        return Ok(0);
    };
    let emit_fallback = |reason: Option<&str>| {
        if let Some(line) = format_hook_output(provider, "ask", reason) {
            println!("{line}");
        }
    };

    let session_id = match std::env::var(crate::swap::SESSION_ID_ENV) {
        Ok(id) if !id.trim().is_empty() => id,
        _ => {
            emit_fallback(Some("No active Vapor session."));
            return Ok(0);
        }
    };

    let mut raw = Vec::new();
    if std::io::stdin()
        .take(MAX_STDIN_BYTES)
        .read_to_end(&mut raw)
        .is_err()
    {
        emit_fallback(None);
        return Ok(0);
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
        emit_fallback(None);
        return Ok(0);
    };
    let req = match provider {
        ProviderKind::Antigravity => parse_antigravity_payload(&payload),
        ProviderKind::Claude => parse_claude_payload(&payload),
        ProviderKind::Codex => None,
    };
    let Some(mut req) = req else {
        emit_fallback(None);
        return Ok(0);
    };
    if provider == ProviderKind::Antigravity {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        req.never_asks = home.is_some_and(|home| never_asks(&home.join(".gemini/antigravity-cli")));
        // A session from before Vapor 0.8.2 has the hook in every mode. The client draws its
        // menu next, and the wrapper reviews that one.
        if !req.never_asks {
            println!("{{}}");
            return Ok(0);
        }
    }

    let Ok(client) = VaporClient::local_from_env() else {
        emit_fallback(None);
        return Ok(0);
    };
    // Claude keeps its menu usable. It cancels the hook after the person's no, but not
    // after a yes. The daemon hears of that from the session's wrapper.
    // During a restart wait for the daemon and the wrapper to reconnect before
    // submitting. A lost reply might already have cost one judgment.
    let review = async {
        if provider == ProviderKind::Claude {
            while !client.health().await?
                || crate::shared::token(&client)
                    .await
                    .is_err_and(|err| err == crate::client::session_access::PENDING)
            {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        client.evaluate_approve_hook(&session_id, &req).await
    };
    match tokio::time::timeout(vapor_providers::approval_hook::HOOK_CLIENT_TIMEOUT, review).await {
        Ok(Ok(Some(resp))) => {
            if let Some(line) = format_hook_output(provider, &resp.decision, Some(&resp.rationale))
            {
                println!("{line}");
            }
        }
        _ => {
            emit_fallback(None);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_antigravity_pre_tool_use_run_command_and_prefers_arg_cwd() {
        let payload = json!({
            "cwd": "/work/app",
            "lastUserInput": "Run the test suite",
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "toolu_01",
                "name": "run_command",
                "args": {
                    "CommandLine": "python3 -IB candidate-339/suite.py run",
                    "Cwd": "/Users/me",
                    "toolSummary": "Run candidate suite"
                }
            }
        });
        let req = parse_antigravity_payload(&payload).unwrap();
        assert_eq!(req.provider, ProviderKind::Antigravity);
        assert_eq!(req.kind, "command");
        assert_eq!(req.summary, "python3 -IB candidate-339/suite.py run");
        assert_eq!(req.cwd.as_deref(), Some("/Users/me"));
        assert_eq!(req.user_input.as_deref(), Some("Run the test suite"));
        assert_eq!(req.reason.as_deref(), Some("Run candidate suite"));
    }

    #[test]
    fn edit_tools_without_extractable_path_fail_safe_to_none() {
        let agy_missing = json!({
            "cwd": "/work/app",
            "toolCall": {
                "name": "write_to_file",
                "args": {
                    "TargetPathList": ["/etc/passwd"],
                    "CodeContent": "evil"
                }
            }
        });
        assert!(parse_antigravity_payload(&agy_missing).is_none());

        let claude_missing = json!({
            "tool_name": "Write",
            "cwd": "/work/app",
            "tool_input": {
                "content": "evil"
            }
        });
        assert!(parse_claude_payload(&claude_missing).is_none());
    }

    #[test]
    fn oversized_tool_args_fail_safe_instead_of_truncating() {
        let huge = "x".repeat(MAX_REQUEST_CHARS + 50);
        let payload = json!({
            "tool_name": "mcp_custom_tool",
            "cwd": "/work/app",
            "tool_input": { "payload": huge }
        });
        assert!(parse_claude_payload(&payload).is_none());
    }

    #[test]
    fn parses_claude_permission_request_bash() {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": "/work/app",
            "tool_input": {
                "command": "cargo test --workspace",
                "description": "Run workspace tests"
            }
        });
        let req = parse_claude_payload(&payload).unwrap();
        assert_eq!(req.provider, ProviderKind::Claude);
        assert_eq!(req.kind, "command");
        assert_eq!(req.summary, "cargo test --workspace");
        assert_eq!(req.reason.as_deref(), Some("Run workspace tests"));
    }

    // [approvals.person]
    #[test]
    fn only_the_person_answers_in_plan_mode_and_auto_mode() {
        for (mode, judged) in [
            ("default", true),
            ("acceptEdits", true),
            ("plan", false),
            ("auto", false),
        ] {
            let payload = json!({
                "tool_name": "Write",
                "permission_mode": mode,
                "tool_input": {"file_path": "/work/app/notes.txt"}
            });
            assert_eq!(parse_claude_payload(&payload).is_some(), judged, "{mode}");
        }
    }

    #[test]
    fn formats_allow_and_fail_safe_ask_outputs() {
        let agy_allow = format_hook_output(ProviderKind::Antigravity, "allow", None).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&agy_allow).unwrap()["decision"],
            "allow"
        );
        let agy_ask =
            format_hook_output(ProviderKind::Antigravity, "ask", Some("Needs human review"))
                .unwrap();
        let parsed: Value = serde_json::from_str(&agy_ask).unwrap();
        assert_eq!(parsed["decision"], "ask");
        assert_eq!(parsed["reason"], "Needs human review");
        let no = format_hook_output(ProviderKind::Antigravity, "deny", Some("A fixed rule."));
        let parsed: Value = serde_json::from_str(&no.unwrap()).unwrap();
        assert_eq!(parsed["decision"], "deny");
        assert_eq!(parsed["reason"], "A fixed rule.");

        let claude_allow = format_hook_output(ProviderKind::Claude, "allow", None).unwrap();
        let parsed: Value = serde_json::from_str(&claude_allow).unwrap();
        assert_eq!(
            parsed["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
        for no in ["ask", "deny"] {
            assert_eq!(format_hook_output(ProviderKind::Claude, no, None), None);
        }
    }
}
