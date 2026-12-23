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

const CONVERSATION: &str = "01a29d9f-6a00-7222-8333-444455556666";

/// The two logins of one client that a session opens on: the one it ran on is at its weekly
/// limit, and the other has room.
fn full_and_free(client: ProviderKind, dir: &Path) -> [AccountRecord; 2] {
    [("full", true), ("free", false)].map(|(name, full)| {
        let mut login = codex_account(name, name, &dir.join(name), false);
        login.provider = client;
        if full {
            login.readiness = AccountReadiness::Limited {
                resets_at_secs: Some(now_secs() + 86_400),
                reason: "weekly".into(),
            };
        }
        login
    })
}

// [sessions.reopen] [limit.switch]
/// A session comes back after a restart, or somebody opens it days later. By then its login has
/// no room, and another login of its client has some. The session goes on there.
#[test]
fn a_session_opens_again_on_a_login_that_has_room() {
    let dir = unique_temp_dir("reopened-on-a-full-login");
    let cwd = dir.to_string_lossy().into_owned();
    let mut stuck = Vec::new();
    for (client, by) in [
        (ProviderKind::Codex, "Vapor"),
        (ProviderKind::Codex, "Rex"),
        (ProviderKind::Claude, "Rex"),
    ] {
        let store = LocalPoolStore::in_memory();
        for login in full_and_free(client, &dir) {
            store.upsert_account(login).unwrap();
        }
        let mut config = RunnerConfig::new(client, cwd.as_str());
        config.allow_cross_provider = false;
        let restored = (by == "Rex").then(|| {
            serde_json::from_value(serde_json::json!({
                "generation": "1", "host": config.host_id, "session": "before", "block": "b-2",
                "server": null, "wrapper": 1, "wrapper_birth": "1", "child": 1,
                "child_birth": "1", "saved": 1, "cwd": cwd, "cwd_key": "", "account": "full",
                "provider": client, "profile_key": "", "conversation": CONVERSATION,
                "relative_file": "", "working": true, "options": {
                    "mode": null, "permissions": "off", "native_review": false,
                    "launch_questions": false, "retries": true, "followup": true, "primer": true,
                },
            }))
            .unwrap()
        });
        if restored.is_none() {
            config.resume = Some(ResumeConversation {
                id: CONVERSATION.into(),
                account: AccountId("full".into()),
            });
        }
        let request = AcquireLeaseRequest {
            session_id: config.session_id.clone(),
            host_id: config.host_id.clone(),
            provider: client,
            tier: config.tier,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let runner = PtySessionRunner::new(config, store)
            .with_claude_auth_check(|_| Some(true))
            .with_rex_recovery(true, restored.map(Box::new), None);
        let lease = runner.acquire(request, None).unwrap();
        let login = lease.map(|lease| lease.account_id.0);
        if login.as_deref() != Some("free") {
            stuck.push(format!("{client:?}, opened by {by}: {login:?}"));
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(
        stuck.is_empty(),
        "these stay on the full login or don't open:\n{}",
        stuck.join("\n")
    );
}

/// A pool without room. After it said so, it has some again a few looks later.
struct RoomLater {
    store: LocalPoolStore,
    free: AccountRecord,
    looks: Mutex<Option<u32>>,
}

impl RoomLater {
    fn look(&self) -> Result<(), String> {
        let mut looks = self.looks.lock().unwrap();
        if let Some(looks) = &mut *looks {
            *looks += 1;
            if *looks == 4 {
                self.store.upsert_account(self.free.clone())?;
            }
        }
        Ok(())
    }
}

impl PoolTransport for RoomLater {
    fn acquire_lease(
        &self,
        req: AcquireLeaseRequest,
    ) -> Result<Option<vapor_proto::Lease>, String> {
        self.look()?;
        let lease = self.store.acquire_lease(req)?;
        if lease.is_none() {
            self.looks.lock().unwrap().get_or_insert(0);
        }
        Ok(lease)
    }
    fn renew_lease(&self, token: LeaseToken, ttl_secs: u64) -> Result<bool, String> {
        self.store.renew_lease(token, ttl_secs)
    }
    fn release_lease(&self, token: LeaseToken) -> Result<(), String> {
        self.store.release_lease(token)
    }
    fn list_accounts(&self) -> Result<Vec<AccountRecord>, String> {
        self.look()?;
        self.store.list_accounts()
    }
}

// [sessions.reopen] [limit.wait]
/// Vapor opens a session again after a restart while every login is full. Nobody sits at its
/// pane. It waits there until a login has room, and then its conversation opens.
#[test]
fn a_session_that_opens_again_without_room_waits_for_some() {
    let dir = unique_temp_dir("reopened-without-room");
    let cwd = dir.to_string_lossy().into_owned();
    let [full, free] = full_and_free(ProviderKind::Claude, &dir);
    let home = PathBuf::from(full.config_dir.as_deref().unwrap());
    let record = vapor_providers::claude::conversation_path(&home, &cwd, CONVERSATION);
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, "{\"type\":\"user\"}\n").unwrap();
    let store = LocalPoolStore::in_memory();
    let mut later = free.clone();
    later.readiness = full.readiness.clone();
    for login in [full.clone(), later] {
        store.upsert_account(login).unwrap();
    }
    let client = dir.join("client");
    write_script(
        &client,
        "#!/bin/sh\nstty -echo\nprintf 'OPENED:%s\\r\\n' \"$*\"\nexit 0\n",
    );
    let mut config = RunnerConfig::new(ProviderKind::Claude, cwd.as_str());
    let soon = Duration::from_millis(20);
    config.pace = Pace {
        idle_recheck: soon,
        rewalk_floor: soon,
        rewalk_unknown: soon,
        rewalk_ceiling: soon,
        ..Pace::default().faster(100)
    };
    config.allow_cross_provider = false;
    config.resume = Some(ResumeConversation {
        id: CONVERSATION.into(),
        account: full.id,
    });
    let pool = RoomLater {
        store,
        free,
        looks: Mutex::default(),
    };
    let screen = BufWriter::default();
    let ended = PtySessionRunner::new(config, pool)
        .with_spawn_customizer(move |_, mut spec| {
            spec.program = client.to_string_lossy().into_owned();
            spec.env.clear();
            spec
        })
        .run_with_writer(screen.clone(), None);
    let screen = screen.text();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        screen.contains(&format!("--resume {CONVERSATION}")),
        "{ended:?}\n{screen}"
    );
}

/// Whether a client that starts with `argv` leaves the files alone: its options say so, or
/// they name no mode and it opens its own conversation again, which brings the mode back.
fn only_plans(argv: &[String], same_client: bool) -> bool {
    let mut mode = None;
    for (index, arg) in argv.iter().enumerate() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        if [
            "--permission-mode",
            "--sandbox",
            "-s",
            "sandbox_mode",
            "default_permissions",
        ]
        .contains(&name)
        {
            mode = value.or(argv.get(index + 1).map(String::as_str));
        }
    }
    match mode {
        Some(mode) => ["plan", "read-only"].contains(&mode.trim_matches(['"', ':'])),
        None => same_client && argv.iter().any(|arg| arg == CONVERSATION),
    }
}

// [sessions.options] [limit.switch] [limit.other-client]
/// The person lets a session only plan or read: with an option at the start, or inside the
/// client. No process that Vapor starts for it later may change files. Claude Code opens a
/// conversation again in plan mode, and Codex with the permissions of its last turn, unless
/// an option names others. Vapor's own `auto` is such an option.
#[test]
fn a_session_that_only_plans_never_gets_a_client_that_edits() {
    let dir = unique_temp_dir("only-plans");
    let cwd = dir.to_string_lossy().into_owned();
    // `claude.rs` knows the type of Claude Code's row for a mode. The name of its field is
    // assumed, since no recording has such a row.
    let claude_rows = [
        serde_json::json!({"type":"permission-mode","permissionMode":"plan",
            "sessionId":CONVERSATION}),
        serde_json::json!({"type":"user","sessionId":CONVERSATION,"cwd":cwd,
            "permissionMode":"plan","message":{"role":"user","content":"Plan the change."}}),
        serde_json::json!({"type":"assistant","sessionId":CONVERSATION,"cwd":cwd,"effort":"max",
            "message":{"id":"msg_1","role":"assistant","model":"claude-opus-5-6",
                "stop_reason":"end_turn","content":[{"type":"text","text":"The plan."}]}}),
    ];
    let codex_rows = [
        serde_json::json!({"timestamp":"2026-12-22T12:00:00.000Z","type":"session_meta",
            "payload":{"id":CONVERSATION,"cwd":cwd,"source":"cli","model_provider":"openai"}}),
        serde_json::json!({"timestamp":"2026-12-22T12:00:01.000Z","type":"turn_context",
            "payload":{"cwd":cwd,"approval_policy":"on-request",
                "permission_profile":{"type":"managed","network":"restricted",
                    "file_system":{"type":"restricted","entries":[{"access":"read",
                        "path":{"type":"special","value":{"kind":"root"}}}]}},
                "active_permission_profile":{"id":":read-only"},
                "model":"gpt-6.3-astra","effort":"max"}}),
    ];
    let mut edits = Vec::new();
    for (client, other, option, rows) in [
        (
            ProviderKind::Claude,
            ProviderKind::Codex,
            ["--permission-mode", "plan"],
            &claude_rows[..],
        ),
        (
            ProviderKind::Codex,
            ProviderKind::Claude,
            ["--sandbox", "read-only"],
            &codex_rows[..],
        ),
    ] {
        let login = |name: &str, provider| {
            let name = format!("{client:?}-{name}");
            let mut login = codex_account(&name, &name, &dir.join(&name), false);
            login.provider = provider;
            login
        };
        let logins = [
            ("opened again", login("own", client), true),
            ("on the next login", login("next", client), false),
            ("in another client", login("other", other), false),
        ];
        let home = PathBuf::from(logins[0].1.config_dir.as_deref().unwrap());
        let record = match client {
            ProviderKind::Claude => {
                vapor_providers::claude::conversation_path(&home, &cwd, CONVERSATION)
            }
            _ => home.join(format!(
                "sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl"
            )),
        };
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&record, rows).unwrap();
        for (said, typed) in [
            ("with an option", &option[..]),
            ("inside the client", &option[..0]),
        ] {
            let store = LocalPoolStore::in_memory();
            for (_, login, _) in &logins {
                store.upsert_account(login.clone()).unwrap();
            }
            let mut config = RunnerConfig::new(client, cwd.as_str());
            config.primer = false;
            config.native_auto_review = true;
            config.approvals.mode = ApprovalMode::Auto;
            config.extra_args = typed.iter().map(|arg| (*arg).to_owned()).collect();
            config.resume = Some(ResumeConversation {
                id: CONVERSATION.into(),
                account: logins[0].1.id.clone(),
            });
            let mut runner = PtySessionRunner::new(config, store);
            runner.remember_what_it_resumes();
            for (what, login, first) in &logins {
                if login.provider != client {
                    // The handoff takes the conversation there, as for a session that was
                    // never opened again.
                    runner.config.resume = None;
                }
                let argv = runner.build_spawn_spec(login, *first).unwrap().argv;
                if !only_plans(&argv, login.provider == client) {
                    edits.push(format!("{client:?}, said {said}, {what}: {argv:?}"));
                }
            }
        }
    }
    assert!(
        edits.is_empty(),
        "these clients may change files:\n{}",
        edits.join("\n")
    );
}

// [sessions.reopen] [limit.other-client]
/// A Codex session that was opened again goes on in Claude Code when no Codex login has room.
/// Claude Code starts a new conversation for it. Vapor neither looks for the Codex file in
/// Claude's folders nor asks Claude Code for its ID.
#[test]
fn claude_is_never_asked_to_resume_a_codex_conversation() {
    let dir = unique_temp_dir("codex-id-in-claude");
    let cwd = dir.to_string_lossy().into_owned();
    let [codex, claude] = [ProviderKind::Codex, ProviderKind::Claude].map(|client| {
        let name = format!("{client:?}");
        let mut login = codex_account(&name, &name, &dir.join(&name), false);
        login.provider = client;
        login
    });
    let store = LocalPoolStore::in_memory();
    for login in [&codex, &claude] {
        store.upsert_account(login.clone()).unwrap();
    }
    let mut config = RunnerConfig::new(ProviderKind::Codex, cwd);
    config.primer = false;
    config.resume = Some(ResumeConversation {
        id: CONVERSATION.into(),
        account: codex.id,
    });
    let runner = PtySessionRunner::new(config, store);
    let argv = runner
        .build_spawn_spec(&claude, false)
        .map(|spec| spec.argv);
    assert!(
        argv.as_ref()
            .is_ok_and(|argv| argv.iter().all(|arg| arg != CONVERSATION)),
        "{argv:?}"
    );
}
