// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sessions that open again. By then their login can be full while another one has room.

use super::*;
use vapor_providers::rex_recovery::Checkpoint;

const CONVERSATION: &str = "01a29d9f-6a00-7222-8333-444455556666";

/// The two logins of one client that a session opens on: the one it ran on is at its weekly
/// limit, and the other has room.
fn full_and_free(client: ProviderKind, dir: &Path) -> [AccountRecord; 2] {
    [("full", "parked"), ("free", "active")].map(|(name, slot)| {
        let mut login = codex_account(name, name, &dir.join(name), false);
        login.provider = client;
        if name == "full" {
            login.readiness = AccountReadiness::Limited {
                resets_at_secs: Some(now_secs() + 86_400),
                reason: "weekly".into(),
            };
        }
        if client == ProviderKind::Antigravity {
            let slot = serde_json::json!({ "state": slot });
            login
                .facets
                .insert(vapor_proto::EXCLUSIVE_SLOT_FACET.into(), slot);
        }
        login
    })
}

fn pool(logins: &[AccountRecord]) -> LocalPoolStore {
    let store = LocalPoolStore::in_memory();
    for login in logins {
        store.upsert_account(login.clone()).unwrap();
    }
    store
}

/// A session that Vapor, or Rex after a restart, opens again. It ran on `login`, which has its
/// conversation in `file`.
fn reopened(
    by: &str,
    login: &AccountRecord,
    cwd: &str,
    file: &Path,
) -> (RunnerConfig, Option<Box<Checkpoint>>) {
    let mut config = RunnerConfig::new(login.provider, cwd);
    config.primer = false;
    let restore = (by == "Rex").then(|| {
        let folder = Path::new(login.config_dir.as_deref().unwrap());
        serde_json::from_value(serde_json::json!({
            "generation": "1", "host": config.host_id, "session": "before", "block": "b-2",
            "server": null, "wrapper": 1, "wrapper_birth": "1", "child": 1, "child_birth": "1",
            "saved": 1, "cwd": cwd, "cwd_key": "", "account": login.id,
            "provider": login.provider, "conversation": CONVERSATION, "relative_file": file,
            "profile_key": vapor_providers::trail::profile_key(folder).unwrap_or_default(),
            "working": true, "options": {
                "mode": null, "permissions": "off", "native_review": false,
                "launch_questions": false, "retries": true, "followup": true, "primer": true,
            },
        }))
        .unwrap()
    });
    if restore.is_none() {
        config.resume = Some(ResumeConversation {
            id: CONVERSATION.into(),
            account: login.id.clone(),
        });
    }
    (config, restore)
}

// [sessions.reopen] [limit.switch]
/// A session comes back after a restart, or somebody opens it days later. By then its login has
/// no room, and another login of its client has some. The session goes on there, unless the
/// person turned "Switch logins at usage limits" off.
#[test]
fn a_session_opens_again_on_a_login_that_has_room() {
    let dir = unique_temp_dir("reopened-on-a-full-login");
    let cwd = dir.to_string_lossy().into_owned();
    let saved = dir.join(vapor_proto::settings::Saved::FILE);
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    fs::write(saved, r#"{"switch-logins":false}"#).unwrap();
    for (client, by, switching, expected) in [
        (ProviderKind::Codex, "Vapor", true, Some("free")),
        (ProviderKind::Codex, "Rex", true, Some("free")),
        (ProviderKind::Claude, "Vapor", true, Some("free")),
        (ProviderKind::Claude, "Rex", true, Some("free")),
        (ProviderKind::Codex, "Vapor", false, None),
        (ProviderKind::Claude, "Vapor", false, None),
        // All its sessions are on the login that has the Mac's slot.
        (ProviderKind::Antigravity, "Vapor", true, Some("free")),
        (ProviderKind::Antigravity, "Vapor", false, Some("free")),
    ] {
        let logins = full_and_free(client, &dir);
        let (mut config, restore) = reopened(by, &logins[0], &cwd, Path::new(""));
        if !switching {
            let home = Some(dir.to_path_buf());
            let choices = Permissions::default();
            let reader = settings::Reader::start(&config, choices, false, home, |_| None).unwrap();
            let initial = reader.request().blocking_recv().unwrap().0;
            config.use_settings(reader, initial);
        }
        let request = asks(&config);
        let runner = PtySessionRunner::new(config, pool(&logins))
            .with_claude_auth_check(|_| Some(true))
            .with_rex_recovery(true, restore, None);
        let lease = runner.acquire(request, None).unwrap();
        let login = lease.map(|lease| lease.account_id.0);
        assert_eq!(login.as_deref(), expected, "{client:?}, opened by {by}");
    }
}

// [sessions.reopen] [move.same-client]
/// The conversation goes along. The daemon hears at once where it goes on, so the next
/// reopening takes it from there.
#[test]
fn a_session_that_opens_on_another_login_keeps_its_conversation() {
    for (client, by) in [
        (ProviderKind::Codex, "Vapor"),
        (ProviderKind::Codex, "Rex"),
        (ProviderKind::Claude, "Rex"),
    ] {
        let dir = unique_temp_dir("reopened-with-its-conversation");
        let cwd = dir.to_string_lossy().into_owned();
        let logins = full_and_free(client, &dir);
        let file = match client {
            ProviderKind::Claude => {
                vapor_providers::claude::conversation_path(Path::new(""), &cwd, CONVERSATION)
            }
            _ => format!("sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl")
                .into(),
        };
        let [had, gets] = ["full", "free"].map(|login| dir.join(login).join(&file));
        let record = serde_json::json!({"type": "session_meta", "payload": {
            "id": CONVERSATION, "cwd": cwd, "model_provider": "openai",
        }});
        fs::create_dir_all(had.parent().unwrap()).unwrap();
        fs::write(&had, format!("{record}\n")).unwrap();

        let program = dir.join("client");
        let says = "#!/bin/sh\nstty -echo\nprintf 'ARGS:%s\\r\\n' \"$*\"\nexit 0\n";
        write_script(&program, says);
        let (config, restore) = reopened(by, &logins[0], &cwd, &file);
        let (tell, told) = mpsc::channel();
        let screen = BufWriter::default();
        PtySessionRunner::new(config, pool(&logins))
            .with_claude_auth_check(|_| Some(true))
            .with_rex_recovery(true, restore, None)
            .with_spawn_customizer(move |_, mut spec| {
                spec.program = program.to_string_lossy().into_owned();
                spec.env.clear();
                spec
            })
            .with_spawn_callback(move |_, _, login, native| {
                let _ = tell.send((login.0.clone(), native.map(str::to_owned)));
            })
            .run_with_writer(screen.clone(), None)
            .unwrap();
        let screen = screen.text();
        assert!(
            screen.contains(&format!("resume {CONVERSATION}")),
            "{client:?}, opened by {by}:\n{screen}"
        );
        let started = ("free".to_owned(), Some(CONVERSATION.to_owned()));
        assert_eq!(told.try_recv(), Ok(started), "{client:?}, opened by {by}");
        let [had, gets] = [had, gets].map(|file| fs::read_to_string(file).unwrap());
        assert_eq!(gets, had, "{client:?}, opened by {by}");
    }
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
    let (config, _) = reopened("Vapor", &codex, &cwd, Path::new(""));
    let runner = PtySessionRunner::new(config, pool(&[codex, claude.clone()]));
    let argv = runner
        .build_spawn_spec(&claude, false)
        .map(|spec| spec.argv);
    assert!(
        argv.as_ref()
            .is_ok_and(|argv| argv.iter().all(|arg| arg != CONVERSATION)),
        "{argv:?}"
    );
}
