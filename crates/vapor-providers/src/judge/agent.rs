// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One app request on one local harness. Reuse the isolated clients and
//! cancellation machinery without entering the approval or rotation loops.

use super::{
    CLAUDE_USAGE_FLAGS, CodexReply, Review, isolated_codex_argv, isolated_command, reply,
    review_status, run_process,
};
use serde_json::{Value, json};
use std::time::Duration;
use vapor_proto::{AccountRecord, ProviderKind};

const INVALID: &str = "Invalid reply from the selected provider.";
const LIMIT: usize = 128 * 1024;

fn arguments(provider: ProviderKind) -> Option<Vec<String>> {
    Some(match provider {
        ProviderKind::Grok => return None,
        ProviderKind::Claude => CLAUDE_USAGE_FLAGS.into_iter()
            .chain([
                "--disable-slash-commands", "--no-session-persistence", "--output-format", "json",
                "--max-turns", "1", "--effort", "low", "--print",
            ])
            .map(str::to_owned)
            .collect(),
        ProviderKind::Codex => isolated_codex_argv(None, None),
        ProviderKind::Antigravity => [
            "--sandbox", "--no-server", "--disable-slash-commands", "--settings",
            r#"{"toolPermission":"strict","allowNonWorkspaceAccess":false,"permissions":{"deny":["read_file(*)","write_file(*)","command(*)","read_url(*)","execute_url(*)","download_url(*)","mcp(*)"]}}"#,
            "--input-format", "stream-json", "--output-format", "stream-json", "--print", "",
        ].map(str::to_owned).into(),
    })
}

fn text(value: &str) -> Result<String, String> {
    if value.trim().is_empty() || value.len() > LIMIT {
        return Err(INVALID.into());
    }
    Ok(value.to_owned())
}

fn value_text(value: &Value) -> Result<String, String> {
    text(value.as_str().ok_or(INVALID)?)
}

fn answer(provider: ProviderKind, output: &[u8]) -> Result<String, String> {
    let frame = |line: &[u8]| reply::decode(line).map_err(|_| INVALID);
    match provider {
        ProviderKind::Grok => Err(INVALID.into()),
        ProviderKind::Claude => {
            let result = frame(output)?;
            review_status(&result)?;
            if result["type"] != "result"
                || result["subtype"] != "success"
                || result["is_error"] != false
                || result["num_turns"] != 1
            {
                return Err(INVALID.into());
            }
            value_text(&result["result"])
        }
        ProviderKind::Codex => {
            let mut reply = CodexReply::Waiting(None);
            for line in std::str::from_utf8(output).map_err(|_| INVALID)?.lines() {
                let event = frame(line.as_bytes())?;
                if !matches!(
                    event["type"].as_str(),
                    Some(
                        "thread.started"
                            | "turn.started"
                            | "item.started"
                            | "item.updated"
                            | "item.completed"
                            | "turn.completed"
                    )
                ) {
                    return Err(INVALID.into());
                }
                reply = reply.event(event, text)?;
            }
            // A message followed by a failed or missing turn end must never reach the app.
            match reply {
                CodexReply::Finished(result) => Ok(result),
                _ => Err(INVALID.into()),
            }
        }
        ProviderKind::Antigravity => {
            let mut answer = None;
            for line in std::str::from_utf8(output).map_err(|_| INVALID)?.lines() {
                let event = frame(line.as_bytes())?;
                if answer.is_some() {
                    return Err(INVALID.into());
                }
                review_status(&event)?;
                match event["event"].as_str() {
                    Some("init") => {}
                    Some("step_update") => {
                        let step = &event["step_update"];
                        review_status(step)?;
                        if !matches!(
                            step["step_type"].as_str(),
                            Some(
                                "user_input"
                                    | "thinking"
                                    | "thought"
                                    | "reasoning"
                                    | "planner_response"
                                    | "agent_response"
                                    | "checkpoint"
                            )
                        ) || !matches!(step["state"].as_str(), Some("ACTIVE" | "DONE"))
                        {
                            return Err(INVALID.into());
                        }
                    }
                    Some("result") => {
                        let result = &event["result"];
                        review_status(result)?;
                        if result["status"] != "SUCCESS" || result["num_turns"] != 1 {
                            return Err(INVALID.into());
                        }
                        answer = Some(value_text(&result["response"])?);
                    }
                    _ => return Err(INVALID.into()),
                }
            }
            answer.ok_or_else(|| INVALID.into())
        }
    }
}

/// Only the host-selected account and fixed options reach the child. A dropped
/// client cancels the entire process group. Never return provider diagnostics.
pub fn complete(
    account: &AccountRecord,
    system: &str,
    user: &str,
    connected: &dyn Fn() -> bool,
) -> Result<String, &'static str> {
    if user.is_empty() || system.len().saturating_add(user.len()) > LIMIT + 1024 {
        return Err("invalidRequest");
    }
    let provider = account.provider;
    let (mut command, _directory) = isolated_command(
        provider,
        account,
        None,
        &arguments(provider).ok_or("providerUnavailable")?,
    )
    .map_err(|_| "providerUnavailable")?;
    // Only the selected profile may override the subscription or destination.
    for key in [
        "OPENAI_BASE_URL",
        "OPENAI_API_BASE",
        "CODEX_BASE_URL",
        "CLAUDE_CODE_USE_FOUNDRY",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_GENAI_USE_VERTEXAI",
    ] {
        command.env_remove(key);
    }
    let prompt = format!("{system}\n\n{user}");
    let input = if provider == ProviderKind::Antigravity {
        format!("{}\n", json!({"event":"user","message":{"content":prompt}}))
    } else {
        prompt
    };
    let review = Review::watch(connected);
    let output = run_process(command, &input, Duration::from_secs(90), review)
        .map_err(|_| "generationFailed")?;
    answer(provider, &output).map_err(|_| "invalidResponse")
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn arbitrary_output_is_rejected_or_bounded(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..4096)) {
            for provider in [ProviderKind::Codex, ProviderKind::Claude, ProviderKind::Antigravity] {
                if let Ok(text) = answer(provider, &bytes) {
                    proptest::prop_assert!(!text.trim().is_empty() && text.len() <= LIMIT);
                }
            }
        }
    }

    #[test]
    fn request_data_cannot_choose_client_options() {
        assert!(arguments(ProviderKind::Grok).is_none());
        let claude = arguments(ProviderKind::Claude).unwrap();
        assert!(claude.windows(2).any(|w| w == ["--tools", ""]));
        assert!(claude.contains(&"--strict-mcp-config".into()));
        assert!(claude.contains(&"--safe-mode".into()));
        let codex = arguments(ProviderKind::Codex).unwrap();
        for capability in [
            "shell_tool",
            "unified_exec",
            "plugins",
            "browser_use",
            "computer_use",
            "apps",
        ] {
            assert!(codex.windows(2).any(|w| w == ["--disable", capability]));
        }
        assert!(
            codex
                .windows(2)
                .any(|w| w == ["-c", r#"web_search="disabled""#])
        );
        assert!(codex.contains(&"--no-subagents".into()));
        assert!(codex.contains(&"mcp_servers={}".into()));
        assert!(codex.contains(&"--ignore-user-config".into()));
        assert!(codex.contains(&"--ignore-rules".into()));
        let agy = arguments(ProviderKind::Antigravity).unwrap();
        assert!(agy.contains(&"--no-server".into()));
        let options = agy.windows(2).find(|w| w[0] == "--settings").unwrap();
        let settings: Value = serde_json::from_str(&options[1]).unwrap();
        assert_eq!(settings["toolPermission"], "strict");
        for tool in [
            "read_file",
            "write_file",
            "command",
            "read_url",
            "execute_url",
            "download_url",
            "mcp",
        ] {
            assert!(
                settings["permissions"]["deny"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(format!("{tool}(*)")))
            );
        }
    }

    #[test]
    fn accept_only_a_successful_final_response() {
        let claude = br#"{"type":"result","subtype":"success","num_turns":1,"is_error":false,"result":"Cloud"}"#;
        assert_eq!(answer(ProviderKind::Claude, claude).unwrap(), "Cloud");
        let codex = r#"{"type":"item.completed","item":{"type":"agent_message","text":"Sun"}}
{"type":"turn.completed"}"#;
        assert_eq!(
            answer(ProviderKind::Codex, codex.as_bytes()).unwrap(),
            "Sun"
        );
        let agy = r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"checkpoint"}}
{"event":"result","result":{"num_turns":1,"status":"SUCCESS","response":"Rain"}}"#;
        assert_eq!(
            answer(ProviderKind::Antigravity, agy.as_bytes()).unwrap(),
            "Rain"
        );
        for bad in [
            codex.lines().next().unwrap().to_owned(),
            codex.replace("turn.completed", "turn.failed"),
            codex.replace("agent_message", "command_execution"),
            format!("{codex}\n{codex}"),
        ] {
            assert!(answer(ProviderKind::Codex, bad.as_bytes()).is_err());
        }
        for bad in [
            agy.replace("SUCCESS", "FAILED"),
            agy.replace("checkpoint", "run_command"),
            agy.replace("DONE", "FAILED"),
            format!("{agy}\n{agy}"),
        ] {
            assert!(answer(ProviderKind::Antigravity, bad.as_bytes()).is_err());
        }
        for bad in [
            br#"{"type":"result","result":"Missing status"}"#.as_slice(),
            br#"{"type":"result","subtype":"success","num_turns":1,"is_error":true,"result":"Failed"}"#,
            br#"{"type":"result","subtype":"success","num_turns":1,"is_error":false,"result":"A","result":"B"}"#,
        ] {
            assert!(answer(ProviderKind::Claude, bad).is_err());
        }
    }
}
