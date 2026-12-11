// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Asking a model, headless and without tools, whether Vapor approves a client's request.
//!
//! A judge runs on one of the person's pooled Claude harnesses, preferably not the one the
//! session runs on. Claude is the only client that can be started with no tools at all:
//! Codex keeps a code-execution tool and Antigravity keeps web search and subagents with
//! every switch Vapor can reach turned off, and a judge reads untrusted screen text, so
//! neither judges. A configured Codex or Antigravity judge is skipped with a reason.
//!
//! Each run starts in an empty private folder with no tools, no MCP servers and no hooks,
//! reads its prompt from stdin, and is asked for one JSON verdict. It runs in a process
//! group of its own, and the whole group is killed when it runs out of time.
//!
//! The decision rules live in [`vapor_core::approval`]; this module only runs the client.

use std::fs;
use std::io::{self, Write as _};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_core::approval::{VERDICT_SCHEMA, Verdict, parse_verdict};
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ApprovalJudge, ProviderKind};

use crate::adapter_for;
use crate::claude_usage::{CLAUDE_USAGE_FLAGS, PrivateTempDir, read_bounded};

/// One client and model that may judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeChoice {
    pub provider: ProviderKind,
    /// The model as the client names it.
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

/// Claude Opus, the mid-tier model of the one client that runs without tools.
#[must_use]
pub fn default_judges() -> Vec<JudgeChoice> {
    vec![JudgeChoice {
        provider: ProviderKind::Claude,
        model: "opus".into(),
    }]
}

/// Most bytes of a judge's output read.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Credentials and switches in Vapor's own environment that would make a client sign in
/// as someone other than the chosen harness, or bill an API account instead of its
/// subscription. A judge never inherits them; only the harness's own settings apply.
pub const API_KEY_VARS: [&str; 15] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CONFIG_DIR",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
];

/// Why `provider` cannot judge, when it cannot.
fn cannot_judge(provider: ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Claude => None,
        ProviderKind::Codex => Some("Codex cannot run without a code-execution tool"),
        ProviderKind::Antigravity => Some("Antigravity cannot run without web search"),
    }
}

/// The harness a judge runs on for `provider`: a ready one enrolled on this host, other
/// than `session` when there is another. `local` says whether a harness is enrolled here.
fn judge_harnesses<'a>(
    provider: ProviderKind,
    accounts: &'a [AccountRecord],
    session: Option<&'a AccountId>,
    local: &'a impl Fn(&AccountRecord) -> bool,
) -> impl Iterator<Item = &'a AccountRecord> {
    let ready = move |account: &&AccountRecord| {
        account.provider == provider
            && matches!(account.readiness, AccountReadiness::Ready)
            && local(account)
    };
    let eligible = accounts.iter().filter(ready);
    eligible
        .clone()
        .filter(move |account| Some(&account.id) != session)
        .chain(eligible.filter(move |account| Some(&account.id) == session))
}

/// Tries each configured judge in order, sharing its timeout across eligible harnesses.
/// The session’s own harness comes last for each judge.
///
/// # Errors
/// Every judge failed: it cannot run without tools, has no ready harness, failed, timed
/// out, or did not answer with a verdict. The error lists each failure.
pub fn run_judge(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
    prompt: &str,
) -> Result<(Verdict, ApprovalJudge), String> {
    let installation = std::env::var_os("HOME")
        .and_then(|home| crate::host_identity::load_host_id(std::path::Path::new(&home)));
    let hostname = crate::host_identity::local_hostname();
    let local = |account: &AccountRecord| {
        crate::host_identity::local_enrollment(account, installation.as_ref(), &hostname)
    };
    run_judge_with(
        config,
        accounts,
        session,
        local,
        |choice, account, timeout| run_one(choice, account, prompt, timeout),
    )
}

fn run_judge_with(
    config: &JudgeConfig,
    accounts: &[AccountRecord],
    session: Option<&AccountId>,
    local: impl Fn(&AccountRecord) -> bool,
    mut run: impl FnMut(&JudgeChoice, &AccountRecord, Duration) -> Result<Verdict, String>,
) -> Result<(Verdict, ApprovalJudge), String> {
    let mut failures = Vec::new();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for choice in &config.judges {
        let name = choice.provider.as_str();
        if let Some(reason) = cannot_judge(choice.provider) {
            failures.push(format!("{name}: {reason}"));
            continue;
        }
        let mut exhausted = 0;
        let candidates: Vec<_> = judge_harnesses(choice.provider, accounts, session, &local)
            .filter(|account| {
                let limited = vapor_core::ranking::account_limit(account, now)
                    || judge_family(&choice.model).is_some_and(|family| {
                        crate::claude_usage::model_limit(account, Some(family), now)
                    });
                exhausted += usize::from(limited);
                !limited
            })
            .collect();
        if exhausted > 0 {
            failures.push(format!(
                "{name}: quota exhausted on {exhausted} ready harness{}",
                if exhausted == 1 { "" } else { "es" }
            ));
        }
        if candidates.is_empty() {
            if exhausted == 0 {
                failures.push(format!("{name}: no ready local harness"));
            }
            continue;
        }
        let started = Instant::now();
        let count = candidates.len();
        for (index, account) in candidates.into_iter().enumerate() {
            let remaining = config.timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                failures.push(format!("{name}: review budget expired"));
                break;
            }
            let remaining_candidates = u32::try_from(count - index).unwrap_or(u32::MAX);
            let budget = remaining / remaining_candidates;
            let attempt_started = Instant::now();
            match run(choice, account, budget) {
                Ok(verdict) => {
                    return Ok((
                        verdict,
                        ApprovalJudge {
                            provider: choice.provider,
                            model: choice.model.clone(),
                            account_id: account.id.clone(),
                        },
                    ));
                }
                Err(e) => failures.push(format!(
                    "{name}: attempt {}/{count} failed after {} ms: {e}",
                    index + 1,
                    attempt_started.elapsed().as_millis(),
                )),
            }
        }
    }
    Err(if failures.is_empty() {
        "no judge is configured".to_string()
    } else {
        failures.join("; ")
    })
}

fn judge_family(model: &str) -> Option<&'static str> {
    use vapor_core::mission_routing::ModelFamily;
    match model {
        "opus" => Some("opus"),
        "sonnet" => Some("sonnet"),
        "fable" => Some("fable"),
        _ => match ModelFamily::release(model)?.0 {
            ModelFamily::Opus => Some("opus"),
            ModelFamily::Sonnet => Some("sonnet"),
            ModelFamily::Fable => Some("fable"),
            _ => None,
        },
    }
}

fn run_one(
    choice: &JudgeChoice,
    account: &AccountRecord,
    prompt: &str,
    timeout: Duration,
) -> Result<Verdict, String> {
    let stdout = run_isolated(
        choice.provider,
        account,
        None,
        &judge_argv(&choice.model),
        prompt,
        timeout,
    )?;
    review_verdict(&stdout)
}

fn review_verdict(stdout: &[u8]) -> Result<Verdict, String> {
    let text = std::str::from_utf8(stdout).map_err(|_| "the reviewer returned invalid UTF-8")?;
    if serde_json::from_str::<Value>(text).is_ok_and(|envelope| {
        envelope
            .get("is_error")
            .is_some_and(|value| value != &Value::Bool(false))
    }) {
        return Err(exit_diagnostic(stdout)
            .unwrap_or("the reviewer reported an error")
            .into());
    }
    parse_verdict(&answer_text(text))
        .map_err(|_| "the reviewer did not return a valid verdict".into())
}

/// Run one host-selected client without exposing the prompt in argv or stderr.
pub(crate) fn run_isolated(
    provider: ProviderKind,
    account: &AccountRecord,
    route: Option<&crate::mission_routing::ModelRoute>,
    args: &[String],
    prompt: &str,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let dir = PrivateTempDir::create()?;
    let work = dir.path().join("work");
    fs::create_dir(&work).map_err(|e| format!("cannot create the helper's folder: {e}"))?;
    let mut spec =
        adapter_for(provider).build_spawn_spec(account, &work.to_string_lossy(), None, &[])?;
    if let Some(route) = route {
        if !route.matches_account(account) {
            return Err("The summary model's enrolled profile changed".into());
        }
        route.bind_spawn(&mut spec)?;
    }

    let mut command = Command::new(&spec.program);
    command.args(args).current_dir(&work);
    for key in API_KEY_VARS {
        command.env_remove(key);
    }
    // The harness's own settings, such as its `CLAUDE_CONFIG_DIR`, apply on top.
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    if let Some(dir) = inherited_config_dir(&spec.env, std::env::var_os("CLAUDE_CONFIG_DIR")) {
        command.env("CLAUDE_CONFIG_DIR", dir);
    }
    run_process(command, prompt, timeout).map_err(|e| e.replace("{program}", &spec.program))
}

/// The `CLAUDE_CONFIG_DIR` a judge keeps from Vapor's own environment: the one a session
/// on a harness that names no folder would use. A harness that names one overrides it.
fn inherited_config_dir(
    harness_env: &[(String, String)],
    inherited: Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if harness_env
        .iter()
        .any(|(key, _)| key == "CLAUDE_CONFIG_DIR")
    {
        return None;
    }
    inherited.filter(|dir| !dir.is_empty())
}

/// Runs `command` in a process group of its own with `prompt` on stdin, and returns what
/// it printed. When it runs past `timeout` the whole group is killed and the run fails.
fn run_process(mut command: Command, prompt: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    vapor_os::process::own_group(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start `{{program}}`: {e}"))?;
    let group = child.id();
    let kill_group = || {
        // The group is the child's own, made by `own_group` above.
        let _ = vapor_os::process::kill_group(group);
    };

    // The prompt goes in on stdin, never in arguments other processes can read.
    let mut stdin = child.stdin.take().ok_or("no input pipe")?;
    let input = prompt.as_bytes().to_vec();
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let stdout = child.stdout.take().ok_or("no output pipe")?;
    let mut stderr = child.stderr.take().ok_or("no error pipe")?;
    let (sent_diagnostic, diagnostic) = mpsc::channel();
    thread::spawn(move || {
        let prefix = read_bounded(&mut stderr, 8192).unwrap_or_default();
        let _ = sent_diagnostic.send(exit_diagnostic(&prefix));
        // Drain the rest without keeping it in memory or making a verbose child fail.
        let _ = io::copy(&mut stderr, &mut io::sink());
    });
    let (sent, output) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(read_bounded(stdout, MAX_OUTPUT_BYTES));
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_group();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                kill_group();
                let _ = child.wait();
                return Err(format!("cannot wait for the client: {e}"));
            }
        }
    };
    // Whatever the client left running goes with it, so its output pipe closes.
    kill_group();
    let left = deadline.saturating_duration_since(Instant::now());
    let stdout = output
        .recv_timeout(left.max(Duration::from_secs(1)))
        .map_err(|_| "the client's output did not end".to_string())??;
    if !status.success() {
        let reason = exit_diagnostic(&stdout).or_else(|| {
            diagnostic
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
                .flatten()
        });
        return Err(match reason {
            Some(reason) => format!("{reason} ({status})"),
            None => format!("the client exited with {status}"),
        });
    }
    Ok(stdout)
}

// Child output can include terminal content and credentials. Return only fixed
// diagnostics and only use them after a nonzero exit.
fn exit_diagnostic(output: &[u8]) -> Option<&'static str> {
    let output = String::from_utf8_lossy(output).to_ascii_lowercase();
    if [
        "rate_limit_error",
        "hit your limit",
        "hit your usage limit",
        "usage limit reached",
    ]
    .iter()
    .any(|phrase| output.contains(phrase))
    {
        Some("the reviewer reported a usage limit")
    } else if [
        "authentication_error",
        "not logged in",
        "invalid bearer token",
    ]
    .iter()
    .any(|phrase| output.contains(phrase))
    {
        Some("the reviewer could not sign in")
    } else {
        None
    }
}

/// The arguments that run Claude Code headless with no tools, MCP servers, hooks or
/// settings files, its answer held to the verdict schema. The prompt is read from stdin.
#[must_use]
pub fn judge_argv(model: &str) -> Vec<String> {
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
        ]
        .map(str::to_string),
    );
    argv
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

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, provider: ProviderKind) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    #[test]
    fn claude_runs_without_tools_mcp_or_hooks_and_reads_the_prompt_from_stdin() {
        let argv = judge_argv("opus");
        let joined = argv.join(" ");
        for needle in [
            "--tools ",
            "--strict-mcp-config",
            "disableAllHooks",
            "--setting-sources",
        ] {
            assert!(joined.contains(needle), "{needle}");
        }
        assert_eq!(argv.last().map(String::as_str), Some("-p"));
    }

    // Regression: Codex and Antigravity judged with tools they keep however they are
    // started, on prompts that hold untrusted screen text.
    #[test]
    fn only_a_client_without_tools_judges() {
        let config = JudgeConfig {
            judges: vec![
                JudgeChoice {
                    provider: ProviderKind::Codex,
                    model: "sol".into(),
                },
                JudgeChoice {
                    provider: ProviderKind::Antigravity,
                    model: "neon".into(),
                },
            ],
            timeout: Duration::from_secs(5),
        };
        let accounts = [
            account("codex:a", ProviderKind::Codex),
            account("agy:a", ProviderKind::Antigravity),
        ];
        let err = run_judge(&config, &accounts, None, "p").unwrap_err();
        assert!(err.contains("code-execution tool"), "{err}");
        assert!(err.contains("web search"), "{err}");
        assert_eq!(default_judges().len(), 1);
    }

    // Regression: the session's own harness judged even when another was ready.
    #[test]
    fn a_judge_prefers_a_harness_other_than_the_sessions() {
        let accounts = [
            account("claude:work", ProviderKind::Claude),
            account("claude:home", ProviderKind::Claude),
        ];
        let own = AccountId("claude:work".into());
        let here = |_: &AccountRecord| true;
        let chosen = judge_harnesses(ProviderKind::Claude, &accounts, Some(&own), &here)
            .next()
            .unwrap();
        assert_eq!(chosen.id.0, "claude:home");
        let alone = judge_harnesses(ProviderKind::Claude, &accounts[..1], Some(&own), &here)
            .next()
            .unwrap();
        assert_eq!(alone.id.0, "claude:work");
    }

    // Regression: a judge could run on a harness pinned to another host, whose login is
    // not on this one.
    #[test]
    fn a_judge_runs_only_on_a_harness_enrolled_on_this_host() {
        let mut elsewhere = account("claude:remote", ProviderKind::Claude);
        elsewhere.pinned_host = Some(vapor_proto::HostId("another-host".into()));
        let accounts = [elsewhere, account("claude:work", ProviderKind::Claude)];
        let own = AccountId("claude:work".into());
        let local =
            |a: &AccountRecord| crate::host_identity::local_enrollment(a, None, "this-host");
        let chosen = judge_harnesses(ProviderKind::Claude, &accounts, Some(&own), &local)
            .next()
            .unwrap();
        assert_eq!(chosen.id.0, "claude:work");
        assert!(
            judge_harnesses(ProviderKind::Claude, &accounts[..1], None, &local)
                .next()
                .is_none()
        );
    }

    #[test]
    fn a_known_exhausted_reviewer_is_skipped_and_reported() {
        use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
        let mut exhausted = account("claude:exhausted", ProviderKind::Claude);
        exhausted.usage = Some(UsageSnapshot {
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(u64::MAX),
                window_secs: 604_800,
            }),
            ..UsageSnapshot::default()
        });
        let error = run_judge_with(
            &JudgeConfig::default(),
            &[exhausted],
            None,
            |_| true,
            |_, _, _| {
                panic!("an exhausted reviewer must not start");
            },
        )
        .unwrap_err();
        assert_eq!(error, "claude: quota exhausted on 1 ready harness");
    }

    #[test]
    fn judge_tries_another_login_when_the_first_fails() {
        let accounts = [
            account("claude:session", ProviderKind::Claude),
            account("claude:limited", ProviderKind::Claude),
            account("claude:available", ProviderKind::Claude),
        ];
        let mut tried = Vec::new();
        let (_, judge) = run_judge_with(
            &JudgeConfig::default(),
            &accounts,
            Some(&accounts[0].id),
            |_| true,
            |_, account, budget| {
                tried.push(account.id.0.clone());
                if account.id == accounts[1].id {
                    assert!(budget <= Duration::from_secs(20));
                    return Err("weekly limit".into());
                }
                Ok(Verdict::Approve {
                    rationale: "A test command.".into(),
                })
            },
        )
        .unwrap();
        assert_eq!(tried, ["claude:limited", "claude:available"]);
        assert_eq!(judge.account_id, accounts[2].id);
    }

    #[test]
    fn envelopes_yield_the_verdict_text() {
        let structured = r#"{"status":"SUCCESS","response":"{\"decision\":\"approve\",\"rationale\":\"x\"}\n","structured_output":{"decision":"approve","rationale":"x"}}"#;
        assert_eq!(
            parse_verdict(&answer_text(structured)),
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

    // Regression: a judge that outlived its time was killed alone, and the wait for its
    // output then hung on whatever it had started.
    #[test]
    fn a_judge_past_its_time_is_killed_with_everything_it_started() {
        let directory =
            std::env::temp_dir().join(format!("vapor-judge-kill-{:x}", rand::random::<u128>()));
        fs::create_dir(&directory).unwrap();
        let pid_file = directory.join("background.pid");
        let mut command = Command::new("sh");
        command.args([
            "-c",
            r#"sleep 30 & echo $! > "$1"; cat >/dev/null; sleep 30"#,
            "judge",
        ]);
        command.arg(&pid_file);
        let started = Instant::now();
        // The shell starts its background sleep and records its id before it reads,
        // within milliseconds, so the judge's time can end at 150 ms with both running.
        let err = run_process(command, "prompt", Duration::from_millis(150)).unwrap_err();
        assert!(err.starts_with("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5));

        // The background sleep was started, and the kill took it with the shell.
        let pid: libc::pid_t = fs::read_to_string(&pid_file)
            .expect("the judge recorded its background process")
            .trim()
            .parse()
            .unwrap();
        let alive = || {
            // SAFETY: signal 0 only checks that the process exists; it sends nothing.
            unsafe { libc::kill(pid, 0) == 0 }
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let survived = alive();
        if survived {
            // SAFETY: as above; this only cleans up after a failed check.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        fs::remove_dir_all(&directory).unwrap();
        assert!(
            !survived,
            "the judge's background process {pid} outlived the kill"
        );
    }

    // Regression: a judge inherited Vapor's own sign-in token instead of using the chosen
    // harness's.
    #[test]
    fn a_judge_never_inherits_vapors_credentials() {
        for key in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
        ] {
            assert!(API_KEY_VARS.contains(&key), "{key}");
        }
    }

    // Regression: a judge on a harness that names no folder lost the `CLAUDE_CONFIG_DIR`
    // its sessions use and ran on `~/.claude` instead.
    #[test]
    fn a_judge_on_a_harness_without_a_folder_keeps_the_inherited_one() {
        let inherited = Some(std::ffi::OsString::from("/profiles/work"));
        assert_eq!(inherited_config_dir(&[], inherited.clone()), inherited);
        let named = [(
            "CLAUDE_CONFIG_DIR".to_string(),
            "/profiles/home".to_string(),
        )];
        assert_eq!(inherited_config_dir(&named, inherited), None);
        assert_eq!(inherited_config_dir(&[], Some("".into())), None);
    }

    #[test]
    fn a_failed_reviewer_envelope_cannot_approve() {
        let reply = br#"{"is_error":true,"structured_output":{"decision":"approve","rationale":"Would run tests"}}"#;
        assert_eq!(
            review_verdict(reply).unwrap_err(),
            "the reviewer reported an error",
        );
        let mut invalid = reply.to_vec();
        let position = invalid.iter().position(|byte| *byte == b'W').unwrap();
        invalid[position] = 0xff;
        assert_eq!(
            review_verdict(&invalid).unwrap_err(),
            "the reviewer returned invalid UTF-8",
        );
    }

    #[test]
    fn reviewer_exit_reports_only_a_fixed_diagnostic() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'rate_limit_error private text' >&2; exit 1"]);
        let error = run_process(command, "prompt", Duration::from_secs(5)).unwrap_err();
        assert!(
            error.starts_with("the reviewer reported a usage limit"),
            "{error}"
        );
        assert!(!error.contains("private text"), "{error}");
    }

    #[test]
    fn a_judge_reads_its_prompt_from_stdin() {
        let mut command = Command::new("cat");
        command.stderr(Stdio::null());
        let out = run_process(command, "the prompt", Duration::from_secs(5)).unwrap();
        assert_eq!(out, b"the prompt");
    }

    #[test]
    fn no_ready_harness_means_no_verdict() {
        let err = run_judge(&JudgeConfig::default(), &[], None, "p").unwrap_err();
        assert_eq!(err, "claude: no ready local harness");
    }
}
