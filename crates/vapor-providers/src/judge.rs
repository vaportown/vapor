//! Asking a model, headless and without tools, whether Vapor approves a client's request.
//!
//! A judge runs on one of the person's pooled harnesses: the first configured client with a
//! ready harness answers, and a judge that fails or times out passes the question to the
//! next. Each run starts in an empty private folder with no tools, no MCP servers and no
//! hooks the client lets a caller turn off, and is asked for one JSON verdict.
//!
//! The decision rules live in [`vapor_core::approval`]; this module only runs the clients.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_core::approval::{VERDICT_SCHEMA, Verdict, parse_verdict};
use vapor_proto::{AccountReadiness, AccountRecord, ApprovalJudge, ProviderKind};

use crate::adapter_for;
use crate::claude_usage::{CLAUDE_USAGE_FLAGS, PrivateTempDir, read_bounded};

/// One client and model that may judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeChoice {
    pub provider: ProviderKind,
    /// The model as the client names it. Codex also takes a family word such as `sol`,
    /// resolved to the newest model of that family the client lists.
    pub model: String,
}

/// The judges to try, in order, and how long each may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeConfig {
    pub judges: Vec<JudgeChoice>,
    pub timeout: Duration,
}

impl Default for JudgeConfig {
    fn default() -> Self {
        Self {
            judges: default_judges(),
            timeout: Duration::from_secs(60),
        }
    }
}

/// A mid-tier model from each client: Claude Opus, Codex Sol, Gemini Neon.
#[must_use]
pub fn default_judges() -> Vec<JudgeChoice> {
    vec![
        JudgeChoice {
            provider: ProviderKind::Claude,
            model: "opus".into(),
        },
        JudgeChoice {
            provider: ProviderKind::Codex,
            model: "sol".into(),
        },
        JudgeChoice {
            provider: ProviderKind::Antigravity,
            model: "Gemini 4 Neon (Medium)".into(),
        },
    ]
}

/// Most bytes of a judge's output read.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// The harness a judge may run on for `provider`: ready, and for Codex not a managed one,
/// whose client runs through a wrapper of its own.
fn harness_for<'a>(
    provider: ProviderKind,
    accounts: &'a [AccountRecord],
) -> Option<&'a AccountRecord> {
    accounts.iter().find(|account| {
        account.provider == provider
            && matches!(account.readiness, AccountReadiness::Ready)
            && !account.id.0.starts_with(crate::managed_codex::PREFIX)
    })
}

/// Asks each configured judge in turn until one answers with a verdict.
///
/// # Errors
/// Every judge failed: no ready harness, the client failed or timed out, or its answer was
/// not a verdict. The error lists each failure.
pub fn run_judge(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    prompt: &str,
) -> Result<(Verdict, ApprovalJudge), String> {
    let mut failures = Vec::new();
    for choice in &config.judges {
        let Some(account) = harness_for(choice.provider, accounts) else {
            failures.push(format!("{}: no ready harness", choice.provider.as_str()));
            continue;
        };
        match run_one(choice, account, prompt, config.timeout) {
            Ok((verdict, model)) => {
                return Ok((
                    verdict,
                    ApprovalJudge {
                        provider: choice.provider,
                        model,
                        account_id: account.id.clone(),
                    },
                ));
            }
            Err(e) => failures.push(format!("{}: {e}", choice.provider.as_str())),
        }
    }
    Err(if failures.is_empty() {
        "no judge is configured".to_string()
    } else {
        failures.join("; ")
    })
}

fn run_one(
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
) -> Result<(Verdict, String), String> {
    let dir = PrivateTempDir::create()?;
    let work = dir.path().join("work");
    fs::create_dir(&work).map_err(|e| format!("cannot create the judge's folder: {e}"))?;
    let schema = dir.path().join("verdict.schema.json");
    fs::write(&schema, VERDICT_SCHEMA).map_err(|e| format!("cannot write the schema: {e}"))?;
    let answer = dir.path().join("answer.txt");

    let spec = adapter_for(choice.provider).build_spawn_spec(
        account,
        &work.to_string_lossy(),
        None,
        &[],
    )?;
    let home = spec
        .env
        .iter()
        .find(|(key, _)| key == "CODEX_HOME")
        .map(|(_, value)| PathBuf::from(value))
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")));
    let model = match choice.provider {
        ProviderKind::Codex => home
            .as_deref()
            .and_then(|home| resolve_codex_model(home, &choice.model))
            .unwrap_or_else(|| choice.model.clone()),
        _ => choice.model.clone(),
    };
    let codex_servers = match (choice.provider, home.as_deref()) {
        (ProviderKind::Codex, Some(home)) => fs::read_to_string(home.join("config.toml"))
            .map_or_else(|_| Vec::new(), |t| mcp_server_names(&t)),
        _ => Vec::new(),
    };
    let argv = judge_argv(
        choice.provider,
        &model,
        prompt,
        &schema,
        &answer,
        &codex_servers,
    );

    let mut command = Command::new(&spec.program);
    command
        .args(&argv)
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start `{}`: {e}", spec.program))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "no output pipe".to_string())?;
    let reader = thread::spawn(move || read_bounded(stdout, MAX_OUTPUT_BYTES));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot wait for the client: {e}"));
            }
        }
    };
    let stdout = reader
        .join()
        .map_err(|_| "the output reader failed".to_string())??;
    if !status.success() {
        return Err(format!("the client exited with {status}"));
    }
    let output = if choice.provider == ProviderKind::Codex {
        fs::read_to_string(&answer).map_err(|e| format!("no answer was written: {e}"))?
    } else {
        String::from_utf8_lossy(&stdout).into_owned()
    };
    let verdict = parse_verdict(&answer_text(&output)).map_err(|e| e.to_string())?;
    Ok((verdict, model))
}

/// The arguments that run `provider` headless on `prompt`, with no tools it lets a caller
/// remove and its answer held to the verdict schema at `schema`. Codex writes its answer to
/// `answer`; the others print it.
#[must_use]
pub fn judge_argv(
    provider: ProviderKind,
    model: &str,
    prompt: &str,
    schema: &Path,
    answer: &Path,
    codex_mcp_servers: &[String],
) -> Vec<String> {
    let schema = schema.to_string_lossy().into_owned();
    match provider {
        ProviderKind::Claude => {
            let mut argv: Vec<String> = CLAUDE_USAGE_FLAGS
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            argv.extend(
                [
                    "--no-session-persistence",
                    "--output-format",
                    "json",
                    "--model",
                    model,
                    "--json-schema",
                    VERDICT_SCHEMA,
                    "-p",
                    prompt,
                ]
                .map(str::to_string),
            );
            argv
        }
        ProviderKind::Codex => {
            let mut argv: Vec<String> = [
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--model",
                model,
                "-c",
                "model_reasoning_effort=\"low\"",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "web_search=\"disabled\"",
            ]
            .map(str::to_string)
            .to_vec();
            for server in codex_mcp_servers {
                argv.push("-c".into());
                argv.push(format!("mcp_servers.{server}.enabled=false"));
            }
            argv.extend([
                "--output-schema".to_string(),
                schema,
                "-o".to_string(),
                answer.to_string_lossy().into_owned(),
                "--".to_string(),
                prompt.to_string(),
            ]);
            argv
        }
        ProviderKind::Antigravity => [
            "-p",
            prompt,
            "--model",
            model,
            "--mode",
            "plan",
            "--disable-slash-commands",
            "--output-format",
            "json",
            "--json-schema",
            &schema,
            "--print-timeout",
            "90s",
        ]
        .map(str::to_string)
        .to_vec(),
    }
}

/// The verdict text inside a client's JSON envelope: its structured output when it has one,
/// else its result or response text. Output that is not an envelope is returned as is.
#[must_use]
pub fn answer_text(output: &str) -> String {
    let Ok(Value::Object(envelope)) = serde_json::from_str::<Value>(output.trim()) else {
        return output.to_string();
    };
    if envelope.contains_key("decision") {
        return output.to_string();
    }
    if let Some(structured @ Value::Object(_)) = envelope.get("structured_output") {
        return structured.to_string();
    }
    ["result", "response"]
        .iter()
        .find_map(|key| envelope.get(*key).and_then(Value::as_str))
        .map_or_else(String::new, str::to_string)
}

/// The newest Codex model of a family such as `sol`, from the client's own model list.
/// A name that already holds a dash is used as given.
fn resolve_codex_model(codex_home: &Path, family: &str) -> Option<String> {
    if family.contains('-') || family.is_empty() {
        return None;
    }
    let cache = fs::read_to_string(codex_home.join("models_cache.json")).ok()?;
    codex_family_model(&cache, family)
}

/// The first slug in a Codex model list that ends in `-<family>`. The list is newest first.
#[must_use]
pub fn codex_family_model(cache_json: &str, family: &str) -> Option<String> {
    let value: Value = serde_json::from_str(cache_json).ok()?;
    let mut slugs = Vec::new();
    collect_slugs(&value, &mut slugs);
    let suffix = format!("-{family}");
    slugs.into_iter().find(|slug| slug.ends_with(&suffix))
}

fn collect_slugs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(slug)) = map.get("slug") {
                out.push(slug.clone());
            }
            for child in map.values() {
                collect_slugs(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_slugs(item, out);
            }
        }
        _ => {}
    }
}

/// Names of the MCP servers a Codex `config.toml` declares, from its `[mcp_servers.<name>]`
/// tables.
#[must_use]
pub fn mcp_server_names(config_toml: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in config_toml.lines() {
        let line = line.trim();
        let Some(name) = line
            .strip_prefix("[mcp_servers.")
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            continue;
        };
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_string());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_runs_without_tools_mcp_or_hooks() {
        let argv = judge_argv(
            ProviderKind::Claude,
            "opus",
            "PROMPT",
            Path::new("/s.json"),
            Path::new("/a.txt"),
            &[],
        );
        let joined = argv.join(" ");
        for needle in [
            "--tools ",
            "--strict-mcp-config",
            "disableAllHooks",
            "--setting-sources",
        ] {
            assert!(joined.contains(needle), "{needle}");
        }
        assert_eq!(
            argv[argv.len() - 2..],
            ["-p".to_string(), "PROMPT".to_string()]
        );
    }

    #[test]
    fn codex_runs_read_only_and_turns_off_each_mcp_server() {
        let argv = judge_argv(
            ProviderKind::Codex,
            "gpt-6.2-sol",
            "-PROMPT",
            Path::new("/s.json"),
            Path::new("/a.txt"),
            &["posthog".into()],
        );
        let joined = argv.join(" ");
        assert!(joined.contains("--sandbox read-only"));
        assert!(joined.contains("mcp_servers.posthog.enabled=false"));
        assert!(joined.contains("approval_policy=\"never\""));
        // A prompt that starts with a dash is still the prompt.
        assert_eq!(
            argv[argv.len() - 2..],
            ["--".to_string(), "-PROMPT".to_string()]
        );
    }

    #[test]
    fn envelopes_yield_the_verdict_text() {
        let agy = r#"{"status":"SUCCESS","response":"{\"decision\":\"approve\",\"rationale\":\"x\"}\n","structured_output":{"decision":"approve","rationale":"x"}}"#;
        assert_eq!(
            parse_verdict(&answer_text(agy)),
            Ok(Verdict::Approve {
                rationale: "x".into()
            })
        );
        let claude =
            r#"{"type":"result","result":"{\"decision\":\"escalate\",\"rationale\":\"y\"}"}"#;
        assert!(matches!(
            parse_verdict(&answer_text(claude)),
            Ok(Verdict::Escalate { .. })
        ));
        assert_eq!(
            answer_text(r#"{"decision":"approve","rationale":"z"}"#),
            r#"{"decision":"approve","rationale":"z"}"#
        );
    }

    #[test]
    fn codex_families_resolve_to_the_newest_listed_model() {
        let cache = r#"{"models":[{"slug":"gpt-6.2-sol"},{"slug":"gpt-6.2-astra"},{"slug":"gpt-6.1-sol"}]}"#;
        assert_eq!(
            codex_family_model(cache, "sol").as_deref(),
            Some("gpt-6.2-sol")
        );
        assert_eq!(codex_family_model(cache, "luna"), None);
    }

    #[test]
    fn mcp_servers_are_read_from_their_tables() {
        let config = "[features]\n[mcp_servers.posthog]\nurl='x'\n[mcp_servers.posthog.http_headers]\n[mcp_servers.node_repl]\n";
        assert_eq!(mcp_server_names(config), vec!["posthog", "node_repl"]);
    }

    #[test]
    fn no_ready_harness_means_no_verdict() {
        let err = run_judge(&JudgeConfig::default(), &[], "p").unwrap_err();
        assert!(err.contains("no ready harness"));
    }
}
