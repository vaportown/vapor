// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Open findings of the rotation matrix that show without a terminal. Each test fails until
//! its fix lands.

use super::*;
use crate::rex::recovery;

// [sessions.options]
/// The person starts a session at `high`, goes on at a higher level, and closes it. Days later
/// Vapor opens it again. It runs what it ran last, not what it was started with.
#[test]
fn a_session_opened_again_later_runs_what_it_ran_last() {
    let dir = unique_temp_dir("reopened-later");
    let cwd = dir.to_string_lossy().into_owned();
    let claude_id = "0f8e6c1a-1111-4222-8333-444455556666";
    let codex_id = "01a29d9f-6a00-7222-8333-444455556666";
    let (claude_home, codex_home) = (dir.join("claude"), dir.join("codex"));
    let claude = claude_account("claude:a", &claude_home, AccountReadiness::Ready);
    let codex = codex_account("codex:a", "A", &codex_home, false);
    let cases = [
        (
            claude,
            claude_id,
            vec!["--model", "claude-opus-5-6", "--effort", "high"],
            vapor_providers::claude::conversation_path(&claude_home, &cwd, claude_id),
            vec![
                serde_json::json!({"type":"attachment","sessionId":claude_id,"cwd":cwd,
                    "attachment":{"type":"ultra_effort_enter"}}),
                serde_json::json!({"type":"assistant","sessionId":claude_id,"cwd":cwd,"effort":"max",
                    "message":{"id":"msg_1","role":"assistant","model":"claude-opus-5-6",
                        "stop_reason":"end_turn","content":[{"type":"text","text":"Done."}]}}),
            ],
            ("claude-opus-5-6", "max", true),
        ),
        (
            codex,
            codex_id,
            vec![
                "--model",
                "gpt-6.3-astra",
                "-c",
                r#"model_reasoning_effort="high""#,
            ],
            codex_home.join(format!(
                "sessions/2026/12/22/rollout-2026-12-22T12-00-00-{codex_id}.jsonl"
            )),
            vec![
                serde_json::json!({"timestamp":"2026-12-22T12:00:00.000Z","type":"session_meta",
                    "payload":{"id":codex_id,"cwd":cwd,"source":"cli","model_provider":"openai"}}),
                serde_json::json!({"timestamp":"2026-12-22T12:00:01.000Z","type":"turn_context",
                    "payload":{"cwd":cwd,"model":"gpt-6.3-astra","effort":"ultra"}}),
            ],
            ("gpt-6.3-astra", "ultra", false),
        ),
    ];
    let mut lost = Vec::new();
    for (login, id, typed, record, rows, wanted) in cases {
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&record, rows).unwrap();

        let mut started = RunnerConfig::new(login.provider, cwd.as_str());
        started.primer = false;
        started.extra_args = typed.into_iter().map(str::to_owned).collect();
        let saved = recovery::for_registration(&started);

        let mut config = RunnerConfig::new(login.provider, cwd.as_str());
        config.primer = false;
        config.allow_cross_provider = false;
        config.resume = Some(ResumeConversation {
            id: id.into(),
            account: login.id.clone(),
        });
        recovery::apply(&mut config, &saved).unwrap();
        let store = LocalPoolStore::in_memory();
        store.upsert_account(login.clone()).unwrap();
        let runner = PtySessionRunner::new(config, store);
        runner.remember_what_it_resumes();
        let argv = runner.build_spawn_spec(&login, true).unwrap().argv;
        let runs = running::Kept::of(login.provider, &argv);
        let runs = (
            runs.model().unwrap_or("none").to_owned(),
            runs.effort().unwrap_or("none").to_owned(),
            runs.has_ultracode(),
        );
        if (runs.0.as_str(), runs.1.as_str(), runs.2) != wanted {
            lost.push(format!(
                "{:?} ran {wanted:?} and opens again with {runs:?}",
                login.provider
            ));
        }
    }
    assert!(lost.is_empty(), "{}", lost.join("\n"));
}
