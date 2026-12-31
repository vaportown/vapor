// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Sessions that open again. By then their login can be full while another one has room.

use super::*;
use vapor_providers::rex_recovery::Checkpoint;

const CONVERSATION: &str = "01a29d9f-6a00-7222-8333-444455556666";

// [missions.recover] [sessions.reopen] A handover can carry the previous
// wrapper's recovery preference. Only the manager reopens a mission.
#[test]
fn rex_recovery_leaves_mission_sessions_to_the_manager() {
    for (mission, worker, enabled) in [
        (true, true, true),
        (true, false, true),
        (false, false, true),
        (false, false, false),
    ] {
        let mut config = RunnerConfig::new(ProviderKind::Codex, "/work");
        config.mission = mission;
        config.worker = worker;
        let runner = PtySessionRunner::new(config, LocalPoolStore::in_memory())
            .with_rex_recovery(enabled, None, None);
        assert_eq!(runner.rex_recovery, enabled && !mission);
    }
}

/// The two logins of one client that a session opens on: the one it ran on is at its weekly
/// limit, and the other has room.
fn full_and_free(client: ProviderKind, dir: &Path) -> [AccountRecord; 2] {
    [("full", "parked"), ("free", "active")].map(|(name, slot)| {
        let mut login = codex_account(name, name, &dir.join(name), false);
        login.usage.as_mut().unwrap().weekly = Some(window(0, None));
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

/// A session that Vapor, Rex after a restart, or a person with its ID opens again. It ran on
/// `login`, which has its conversation in `file`.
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
    if by == "a person" {
        config.extra_args = open_command(login.provider, CONVERSATION);
    } else if restore.is_none() {
        config.resume = Some(ResumeConversation {
            id: CONVERSATION.into(),
            account: login.id.clone(),
        });
    }
    (config, restore)
}

// [sessions.reopen] [limit.switch]
/// A session comes back after a restart, or somebody opens it days later. By then its login has
/// no room, and another login of its client has some. The session goes on there. With "Switch
/// logins at usage limits" off, it opens on its own login and waits.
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
        (ProviderKind::Codex, "Vapor", false, Some("full")),
        (ProviderKind::Claude, "Vapor", false, Some("full")),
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

// [sessions.reopen] [limit.wait]
/// No login has room. Unlike a new session, one that opens again does so all the same: on its
/// own login, where its conversation is, or on another if its own can't run it again.
#[test]
fn a_session_opens_again_although_no_login_has_room() {
    use vapor_proto::{dispatch::Started, home::Family};
    let dir = unique_temp_dir("reopened-without-room");
    let cwd = dir.to_string_lossy().into_owned();
    for (case, expected) in [
        ("its login comes back", Some("full")),
        ("its login is on hold", Some("free")),
        ("its login lacks the model", Some("free")),
        ("a new session", None),
    ] {
        let mut logins = full_and_free(ProviderKind::Claude, &dir);
        logins[1].readiness = logins[0].readiness.clone();
        let (mut config, _) = reopened("Vapor", &logins[0], &cwd, Path::new(""));
        match case {
            "its login is on hold" => {
                logins[0].readiness = AccountReadiness::Limited {
                    resets_at_secs: None,
                    reason: vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD.into(),
                };
            }
            "its login lacks the model" => {
                let (sonnet, opus) = ("claude-sonnet-5-6", "claude-opus-5-6");
                offers(
                    &dir,
                    &[("full", "sonnet", sonnet, &[]), ("free", "opus", opus, &[])],
                );
                let (family, effort) = (Family::Opus, None);
                config.started = Some((dir.to_path_buf(), Started::new(family, effort)));
            }
            "a new session" => config.resume = None,
            _ => {}
        }
        let request = asks(&config);
        let runner =
            PtySessionRunner::new(config, pool(&logins)).with_claude_auth_check(|_| Some(true));
        let lease = runner.acquire(request, None).unwrap();
        let login = lease.map(|lease| lease.account_id.0);
        assert_eq!(login.as_deref(), expected, "{case}");
    }
}

/// The person keeps one login apart, such as the one for work. A session from there opens
/// nowhere else, although another login has room, and no other session opens there.
#[test]
fn a_session_opens_on_its_own_side_of_a_separate_login() {
    let dir = unique_temp_dir("reopened-beside-a-separate-login");
    let cwd = dir.to_string_lossy().into_owned();
    for client in [ProviderKind::Codex, ProviderKind::Claude] {
        for (separate, by) in [("full", "Vapor"), ("full", "Rex"), ("free", "Vapor")] {
            let mut logins = full_and_free(client, &dir);
            let one = logins.iter_mut().find(|login| login.id.0 == separate);
            one.unwrap().set_sharing(vapor_proto::Sharing::Separate);
            let (config, restore) = reopened(by, &logins[0], &cwd, Path::new(""));
            let request = asks(&config);
            let runner = PtySessionRunner::new(config, pool(&logins))
                .with_claude_auth_check(|_| Some(true))
                .with_rex_recovery(true, restore, None);
            let lease = runner.acquire(request, None).unwrap();
            let login = lease.map(|lease| lease.account_id.0);
            let case = format!("{client:?}, {separate} is separate, opened by {by}");
            assert_eq!(login.as_deref(), Some("full"), "{case}");
        }
    }
}

/// The same for a conversation that the person names, as in `claude --resume <id>`. If they also
/// name the separate login, the conversation comes there.
#[test]
fn a_named_conversation_opens_on_its_own_side_of_a_separate_login() {
    use ProviderKind::{Claude, Codex};
    let dir = unique_temp_dir("named-beside-a-separate-login");
    let cwd = dir.to_string_lossy().into_owned();
    let file = |client| match client {
        Claude => vapor_providers::claude::conversation_path(Path::new(""), &cwd, CONVERSATION),
        _ => format!("sessions/2026/12/22/rollout-2026-12-22T12-00-00-{CONVERSATION}.jsonl").into(),
    };
    let open = &["--resume", CONVERSATION][..];
    let copy = &["--resume", CONVERSATION, "--fork-session"][..];
    let codex_open = &["resume", CONVERSATION][..];
    let codex_copy = &["fork", CONVERSATION][..];
    // The pool takes equal logins in the order of their names.
    for (client, holder, args, case, expected) in [
        (Claude, "", open, "", Some("home")),
        (Claude, "home", open, "", Some("home")),
        (Claude, "home", open, "chosen", Some("a-work")),
        (Claude, "a-work", open, "", Some("a-work")),
        (Claude, "a-work", open, "held", None),
        // Nobody chose a login that only stands in for a full client.
        (Claude, "home", open, "stands in", Some("home")),
        (Claude, "a-work", copy, "", Some("a-work")),
        (Codex, "home", codex_open, "", Some("home")),
        (Codex, "home", codex_open, "chosen", Some("a-work")),
        (Codex, "a-work", codex_open, "", Some("a-work")),
        (Codex, "a-work", codex_open, "held", None),
        (Codex, "a-work", codex_copy, "", Some("a-work")),
    ] {
        let logins = ["a-work", "home"].map(|name| {
            let there = dir.join(name).join(file(client));
            let _ = fs::remove_file(&there);
            if name == holder {
                fs::create_dir_all(there.parent().unwrap()).unwrap();
                fs::write(there, "{}\n").unwrap();
            }
            let mut login = codex_account(name, name, &dir.join(name), false);
            login.provider = client;
            if name == "a-work" && case != "stands in" {
                login.set_sharing(vapor_proto::Sharing::Separate);
                if case == "held" {
                    let reason = "test".into();
                    login.readiness = AccountReadiness::Held { reason };
                }
            }
            login
        });
        let mut config = RunnerConfig::new(client, &cwd);
        config.extra_args = args.iter().map(|&word| word.to_owned()).collect();
        config.pin_initial_provider = case != "stands in";
        let names_one = ["chosen", "stands in"].contains(&case);
        config.first_login = names_one.then(|| logins[0].id.clone());
        let request = asks(&config);
        let runner =
            PtySessionRunner::new(config, pool(&logins)).with_claude_auth_check(|_| Some(true));
        runner.remember_what_it_resumes();
        let lease = runner.acquire(request, None).unwrap();
        let login = lease.map(|lease| lease.account_id.0);
        assert_eq!(
            login.as_deref(),
            expected,
            "in {holder:?}, {case}: {args:?}"
        );
        if case == "held" {
            let client = client.as_str();
            let why = format!("No eligible harness for `{client}` (1 held, 1 separate).");
            let says = runner.no_login_to_start();
            assert!(says.starts_with(&why), "{says}");
        }
    }
}

// [sessions.reopen] [limit.switch]
/// The conversation goes along. The daemon hears at once where it goes on, so the next
/// reopening takes it from there. One that can't be copied opens where it is, although that
/// login is full.
#[test]
fn a_session_that_opens_on_another_login_keeps_its_conversation() {
    for (client, by, expected) in [
        (ProviderKind::Codex, "Vapor", "free"),
        (ProviderKind::Codex, "Rex", "free"),
        (ProviderKind::Codex, "a person", "free"),
        (ProviderKind::Claude, "Rex", "free"),
        (ProviderKind::Claude, "a person", "free"),
        // The other login has a file of its own for this conversation.
        (ProviderKind::Codex, "Vapor", "full"),
        (ProviderKind::Codex, "a person", "full"),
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
        if expected == "full" {
            let other = format!("rollout-2026-12-21T12-00-00-{CONVERSATION}.jsonl");
            let other = dir.join("free/sessions/2026/12/21").join(other);
            fs::create_dir_all(other.parent().unwrap()).unwrap();
            fs::write(other, "{}\n").unwrap();
        }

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
        // Codex itself shows what the person opened.
        let id = (client, by) != (ProviderKind::Codex, "a person");
        let started = (expected.to_owned(), id.then(|| CONVERSATION.to_owned()));
        assert_eq!(told.try_recv(), Ok(started), "{client:?}, opened by {by}");
        let [had, gets] = [had, gets].map(|file| fs::read_to_string(file).ok());
        let gets = gets.is_some_and(|gets| Some(gets) == had);
        assert_eq!(gets, expected == "free", "{client:?}, opened by {by}");
    }
}

// [sessions.reopen] [limit.switch]
/// Claude Code copies a conversation for the login that opens it, and only the copy grows.
/// Vapor 0.7.85 saved the ID from before. A branch that the person made isn't such a copy.
#[test]
fn a_restored_session_opens_the_copy_that_was_made_for_its_login() {
    const COPY: &str = "01a29d9f-6a00-7222-8333-444455557777";
    for (made_for, expected) in [("full", COPY), ("another", CONVERSATION)] {
        let dir = unique_temp_dir("restored-copy");
        let cwd = dir.to_string_lossy().into_owned();
        let logins = full_and_free(ProviderKind::Claude, &dir);
        let file = |id: &str| vapor_providers::claude::conversation_path(Path::new(""), &cwd, id);
        let row = |at: &str, from: Option<&str>| {
            let from = from.map(|id| serde_json::json!({"sessionId": id, "messageUuid": at}));
            serde_json::json!({"type": "user", "uuid": at, "timestamp": at, "forkedFrom": from})
        };
        let (early, late) = ("2026-12-23T08:00:00.000Z", "2026-12-23T14:00:00.000Z");
        for (id, owner, rows) in [
            (CONVERSATION, "another", vec![row(early, None)]),
            (
                COPY,
                made_for,
                vec![row(early, Some(CONVERSATION)), row(late, None)],
            ),
        ] {
            let path = dir.join("full").join(file(id));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let owner = serde_json::json!({"type": "session-owner", "accountUuid": owner});
            let rows = std::iter::once(owner).chain(rows);
            let rows: String = rows.map(|row| format!("{row}\n")).collect();
            fs::write(path, rows).unwrap();
        }
        let account = serde_json::json!({"oauthAccount": {"accountUuid": "full"}});
        fs::write(dir.join("full/.claude.json"), account.to_string()).unwrap();
        let (config, restore) = reopened("Rex", &logins[0], &cwd, &file(CONVERSATION));
        let runner =
            PtySessionRunner::new(config, pool(&logins)).with_rex_recovery(true, restore, None);
        for login in &logins {
            let argv = runner.build_spawn_spec(login, true).unwrap().argv;
            let opens = argv.windows(2).any(|pair| pair == ["--resume", expected]);
            assert!(opens, "{made_for}: {argv:?}");
            let has = dir.join(login.id.0.as_str()).join(file(expected));
            assert!(has.is_file(), "{made_for}: {}", login.id.0);
        }
    }
}

/// Another session began from the same conversation on a second login, and moved to this login
/// later, so its files are here too. After a restart Rex brings both panes back, and two clients
/// never write to one conversation.
#[test]
fn a_restored_session_leaves_the_copy_of_another_session_alone() {
    const THERE: &str = "01a29d9f-6a00-7222-8333-444455557777";
    const MOVED: &str = "01a29d9f-6a00-7222-8333-444455558888";
    let row = |hour: u8, from: Option<&str>| {
        let at = format!("2026-12-23T{hour:02}:00:00.000Z");
        let from = from.map(|id| serde_json::json!({"sessionId": id, "messageUuid": at}));
        serde_json::json!({"type": "user", "uuid": at, "timestamp": at, "forkedFrom": from})
    };
    for (case, mine) in [
        ("went on", vec![row(8, None), row(12, None)]),
        ("stood idle", vec![row(8, None)]),
    ] {
        let dir = unique_temp_dir("restored-beside-a-copy");
        let cwd = dir.to_string_lossy().into_owned();
        let logins = full_and_free(ProviderKind::Claude, &dir);
        let file = |id: &str| vapor_providers::claude::conversation_path(Path::new(""), &cwd, id);
        let there = vec![row(8, Some(CONVERSATION)), row(10, None)];
        let moved = vec![row(8, Some(THERE)), row(10, Some(THERE)), row(14, None)];
        for (id, owner, rows) in [
            (CONVERSATION, "full", mine),
            (THERE, "another", there),
            (MOVED, "full", moved),
        ] {
            let path = dir.join("full").join(file(id));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let owner = serde_json::json!({"type": "session-owner", "accountUuid": owner});
            let rows = std::iter::once(owner).chain(rows);
            let rows: String = rows.map(|row| format!("{row}\n")).collect();
            fs::write(path, rows).unwrap();
        }
        let account = serde_json::json!({"oauthAccount": {"accountUuid": "full"}});
        fs::write(dir.join("full/.claude.json"), account.to_string()).unwrap();
        let (config, restore) = reopened("Rex", &logins[0], &cwd, &file(CONVERSATION));
        let runner =
            PtySessionRunner::new(config, pool(&logins)).with_rex_recovery(true, restore, None);
        let argv = runner.build_spawn_spec(&logins[0], true).unwrap().argv;
        let opens = argv.windows(2).find(|pair| pair[0] == "--resume");
        assert_eq!(
            opens.map(|pair| pair[1].as_str()),
            Some(CONVERSATION),
            "{case}"
        );
    }
}

// [sessions.reopen]
/// Vapor ended in the middle of a turn, and Rex opens the session again. The daemon confirms
/// that the turn may go on, and after a restart it can need longer than the client. Vapor types
/// then what the client would have got at its start, unless the person has typed.
#[test]
fn an_interrupted_turn_goes_on_when_the_daemon_answers_late() {
    for (typed, client_reads) in [
        (None, r#"local $/ = "\r"; print scalar <STDIN>"#),
        // It waits a moment for more than the person typed.
        (
            Some("x"),
            "sysread(STDIN, $_, 9); print; system(q(stty min 0 time 5)); print <STDIN>",
        ),
    ] {
        let dir = unique_temp_dir("reopened-before-the-daemon");
        let cwd = dir.to_string_lossy().into_owned();
        let logins = full_and_free(ProviderKind::Claude, &dir);
        let file = vapor_providers::claude::conversation_path(Path::new(""), &cwd, CONVERSATION);
        let conversation = dir.join("free").join(&file);
        fs::create_dir_all(conversation.parent().unwrap()).unwrap();
        fs::write(conversation, "{}\n").unwrap();
        let program = dir.join("client");
        fs::write(dir.join("frame"), vapor_vt::samples::CLAUDE_IDLE).unwrap();
        write_script(
            &program,
            &format!(
                "#!/bin/sh\nstty raw -echo\nprintf '%s' \"$*\" > '{cwd}/opened'\ncat '{cwd}/frame'\n\
                 perl -e 'alarm 20; {client_reads}' > '{cwd}/received'\n"
            ),
        );
        let (mut config, restore) = reopened("Rex", &logins[1], &cwd, &file);
        config.auto_continue = true;
        config.pace = Pace::default().faster(5);
        config.pace.launch_word = Duration::ZERO;
        let (daemon, word) = mpsc::sync_channel(1);
        let (keys, person) = mpsc::channel();
        if let Some(typed) = typed {
            keys.send(typed.as_bytes().to_vec()).unwrap();
        }
        let runner = PtySessionRunner::new(config, pool(&logins))
            .with_claude_auth_check(|_| Some(true))
            .with_rex_recovery(true, restore, Some(word));
        let policy = runner.approval_control.current();
        runner
            .with_spawn_customizer(move |_, mut spec| {
                spec.program = program.to_string_lossy().into_owned();
                spec
            })
            .with_spawn_callback(move |_, _, _, _| daemon.try_send(policy).unwrap())
            .run_with_writer(BufWriter::default(), Some(person))
            .unwrap();
        let [opened, received] =
            ["opened", "received"].map(|name| fs::read_to_string(dir.join(name)).unwrap());
        assert!(opened.contains(CONVERSATION) && !opened.contains(CONTINUE_PROMPT));
        match typed {
            Some(typed) => assert_eq!(received, typed),
            None => assert!(received.contains(CONTINUE_PROMPT), "{received:?}"),
        }
    }
}

/// `/cd` and a worktree move a conversation of Claude Code to another folder, and only there it
/// opens. Rex brings its pane back in the folder where the session started.
#[test]
fn a_session_opens_again_in_the_folder_to_which_it_moved() {
    for by in ["Rex", "Vapor", "a person"] {
        let dir = unique_temp_dir("reopened-in-another-folder");
        let cwd = dir.to_string_lossy().into_owned();
        fs::write(dir.join("tools.json"), "{}").unwrap();
        fs::create_dir(dir.join("moved")).unwrap();
        let moved = format!("{cwd}/moved");
        let logins = full_and_free(ProviderKind::Claude, &dir);
        let file = vapor_providers::claude::conversation_path(Path::new(""), &moved, CONVERSATION);
        let had = dir.join("full").join(&file);
        fs::create_dir_all(had.parent().unwrap()).unwrap();
        let rows = [&cwd, &moved].map(|cwd| serde_json::json!({"type": "user", "cwd": cwd}));
        fs::write(&had, format!("{}\n{}\n", rows[0], rows[1])).unwrap();
        let (mut config, restore) = reopened(by, &logins[0], &cwd, &file);
        let tools = ["--mcp-config", "tools.json"].map(str::to_owned);
        config.extra_args.splice(0..0, tools);
        if let Some(saved) = &restore {
            let known = crate::rex::recovery::verify_account(saved, &logins[0]);
            assert_eq!(known, Ok(()));
        }
        let runner =
            PtySessionRunner::new(config, pool(&logins)).with_rex_recovery(true, restore, None);
        for login in &logins {
            let spec = runner.build_spawn_spec(login, true).unwrap();
            assert_eq!(spec.cwd, moved, "{by}");
            let tools = format!("{cwd}/tools.json");
            assert!(spec.argv.contains(&tools), "{by}: {:?}", spec.argv);
            assert!(dir.join(&login.id.0).join(&file).is_file(), "{by}");
        }
    }
}

/// Claude Code cuts the name of a project whose folder has a long path, and ends it with a
/// number made from the whole path.
#[test]
fn a_session_in_a_folder_with_a_long_path_opens_on_another_login() {
    let dir = unique_temp_dir("reopened-in-a-long-folder");
    let logins = full_and_free(ProviderKind::Claude, &dir);
    let folder = dir.join("a".repeat(120)).join("b".repeat(120));
    fs::create_dir_all(&folder).unwrap();
    let cwd = folder.to_string_lossy().into_owned();
    let file = vapor_providers::claude::conversation_path(Path::new(""), &cwd, CONVERSATION);
    let [had, gets] = ["full", "free"].map(|login| dir.join(login).join(&file));
    fs::create_dir_all(had.parent().unwrap()).unwrap();
    fs::write(&had, "{}\n").unwrap();
    let (config, _) = reopened("Vapor", &logins[0], &cwd, &file);
    let runner = PtySessionRunner::new(config, pool(&logins));
    let opened = runner.build_spawn_spec(&logins[1], true);
    assert_eq!(opened.map(drop), Ok(()));
    assert!(gets.is_file());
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

/// Claude Code copied the conversation for another login, so nothing comes to its first ID any
/// more. Somebody who types that ID gets what was said since, or a choice if the agent went on
/// in two copies.
#[test]
fn a_typed_id_from_before_a_move_leads_to_where_the_conversation_went_on() {
    use serde_json::json;
    let ids = [2, 3, 4].map(|n| format!("01a29d9f-6a00-7222-8333-00000000000{n}"));
    let [copy, branch, other] = ids.each_ref().map(String::as_str);
    let dir = unique_temp_dir("reopened-by-an-old-id");
    let cwd = dir.to_string_lossy().into_owned();
    let logins = full_and_free(ProviderKind::Claude, &dir);
    let write = |login: &AccountRecord, id: &str, owner: &str, answered: Option<&str>| {
        let first = "2026-12-23T08:00:00.000Z";
        let from = answered.map(|_| json!({"sessionId": CONVERSATION, "messageUuid": first}));
        let row = |kind: &str, at: &str| json!({"type": kind, "uuid": at, "timestamp": at});
        let mut rows = vec![
            json!({"type": "session-owner", "accountUuid": owner, "sessionId": id}),
            row("user", first),
        ];
        rows[1]["forkedFrom"] = json!(from);
        rows.extend(answered.map(|at| row("assistant", at)));
        let folder = Path::new(login.config_dir.as_deref().unwrap());
        let path = claude::conversation_path(folder, &cwd, id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows: Vec<_> = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(path, rows.concat()).unwrap();
    };
    let beside = |open: &str, words: &[&str]| {
        let mut config = RunnerConfig::new(ProviderKind::Claude, &cwd);
        config.extra_args = words.iter().map(|word| word.to_string()).collect();
        let open = open.to_owned();
        let mut runner = PtySessionRunner::new(config, pool(&logins))
            .with_open_conversations(move |id| (id == open).then(|| "Fix the tests".into()));
        let told = runner.name_what_continues()?.is_some();
        runner.opens_it_alone()?;
        Ok::<_, String>((told, runner.config.extra_args.join(" ")))
    };
    let typed = |words: &[&str]| beside("", words);
    write(&logins[0], CONVERSATION, "one", None);
    write(&logins[1], copy, "two", Some("2026-12-23T12:00:00.000Z"));
    // The person made this one with `/branch`, and can go back to the original.
    write(&logins[0], branch, "one", Some("2026-12-23T14:00:00.000Z"));
    let opens = |id: &str| format!("--resume {id}");
    assert_eq!(typed(&["--resume", CONVERSATION]), Ok((true, opens(copy))));
    for id in [copy, branch] {
        assert_eq!(typed(&["--resume", id]), Ok((false, opens(id))));
    }
    // A script and a fork mean this very ID.
    for option in ["--print", "--fork-session"] {
        let words = [option, "--resume", CONVERSATION];
        assert_eq!(typed(&words), Ok((false, words.join(" "))));
        assert_eq!(beside(CONVERSATION, &words), typed(&words));
    }
    // A second client would write into the file that a running session has open.
    for words in [&["--resume", CONVERSATION][..], &["--resume", copy]] {
        let refused = beside(copy, words).unwrap_err();
        assert!(refused.contains("open: Fix the tests. "), "{refused}");
    }
    write(&logins[0], other, "three", Some("2026-12-23T16:00:00.000Z"));
    let ask = typed(&["--resume", CONVERSATION]).unwrap_err();
    let listed = |id: &str| ask.find(&format!(" vapor claude --resume {id}"));
    assert!(listed(other) < listed(copy), "{ask}");
    assert!(listed(other).is_some() && listed(branch).is_none(), "{ask}");
}
