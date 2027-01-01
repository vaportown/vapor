// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::rex_link::tests::{FakeRex, groups, until, willing};
use std::fs;
use std::path::PathBuf;
use vapor_proto::home::Rex;
use vapor_proto::{AccountId, PoolEvent};
use vapor_providers::claude::conversation_path;
use vapor_providers::session_options::Choices;

/// A daemon with this Rex, and a login of two clients.
pub(crate) async fn daemon(fake: &FakeRex) -> DaemonState {
    with_logins(fake.daemon()).await
}

pub(crate) async fn with_logins(state: DaemonState) -> DaemonState {
    for provider in ["claude", "codex"] {
        let folder = state.effective_home_dir().join("logins").join(provider);
        let login = json!({
            "id": format!("{provider}:a"), "label": "a", "provider": provider,
            "config_dir": folder, "readiness": "ready", "active_sessions": 0,
            "active_frontier_sessions": 0, "supports_images": true,
        });
        let login = serde_json::from_value(login).unwrap();
        state.upsert_account(login).await.unwrap();
    }
    state
}

fn session(key: &str, prompt: &str) -> NewSession {
    NewSession {
        openrouter_model: None,
        key: key.into(),
        prompt: prompt.into(),
        title: None,
        family: Family::Fable,
        effort: Some(Effort::High),
        ultra: false,
        folder: "/".into(),
        mission_folder: None,
        login: None,
        mission: None,
    }
}

pub(crate) fn opens(asked: &[Value]) -> Vec<&Value> {
    asked.iter().filter(|ask| ask["run"] == "open").collect()
}

pub(in crate::home) fn add_connection(
    home: &Path,
    id: &str,
    payer: &str,
) -> vapor_proto::connection::Selection {
    use vapor_providers::connections::{Edit, edit};
    let c = serde_json::from_value(json!({
        "id": id, "source": "codex-api", "model": "code-eu",
        "payer": payer, "credential_env": "EXAMPLE_TEAM_KEY"
    }))
    .unwrap();
    edit(home, Edit::Add(c)).unwrap().unwrap()
}

// [prompt.choice] [prompt.default]
#[tokio::test]
async fn saving_a_connection_keeps_the_subscription_choice_and_rechecks_the_folder_and_revision() {
    use vapor_providers::connections::{Edit, edit};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    let selected = add_connection(&home, "work", "Tools");
    let path = home.join("app");
    fs::create_dir_all(&path).unwrap();
    let choice = Choice {
        folder: Some(path.to_str().unwrap().into()),
        ..Choice::on_connection(&selected)
    };
    let before = crate::home::read(&state);
    let wrong = Choice {
        target: Target::Model(Family::Opus),
        ..choice.clone()
    };
    assert!(models::set_default(&state, wrong).await.is_err());
    let catalog = connections::catalog(&state).unwrap();
    edit(
        &home,
        Edit::Bind {
            id: selected.id.clone(),
            path: path.clone(),
        },
    )
    .unwrap();
    assert!(models::set_default(&state, choice.clone()).await.is_err());
    edit(&home, Edit::Unbind(path)).unwrap();
    let feed = state.home_signal().subscribe();
    assert_eq!(
        models::set_default(&state, choice.clone()).await,
        Ok(HomeReply::Done)
    );
    assert!(feed.has_changed().unwrap());
    assert_ne!(catalog, connections::catalog(&state).unwrap());
    let after = crate::home::read(&state);
    assert!(after.choices.connection_policy.defaults[&ProviderKind::Codex].matches(&selected));
    assert_eq!(after.choices.default, before.choices.default);
    assert_eq!(after.choices.recent, before.choices.recent);
    assert!(!after.usage.logins.is_empty());
    assert!(
        connections::ordinary(&state, choice.folder.as_deref().unwrap())
            .await
            .is_ok()
    );

    vapor_providers::connections::forget_default(&home, ProviderKind::Codex).unwrap();
    edit(&home, Edit::Remove(selected.id.clone())).unwrap();
    add_connection(&home, "work", "Another payer");
    assert!(models::set_default(&state, choice).await.is_err());
}

// [prompt.choice] [prompt.start] [usage.actions]
#[tokio::test]
async fn connections_only_blocks_old_requests_and_keeps_the_named_choices() {
    use vapor_proto::home::HomeRequest;
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    let selected = add_connection(&home, "work", "Tools");
    let ordinary = crate::home::read(&state);
    assert!(!ordinary.usage.logins.is_empty());
    models::started(&state, &ordinary.choices.default);
    let login = state.accounts().await.remove(0);
    crate::home::usage::items::sign_in_needed(&state, &login);
    state.connections_only_for_test(true);
    let after = crate::home::read(&state);
    assert!(after.choices.connection_policy.connections_only);
    assert_eq!(after.choices.connections, [selected]);
    assert!(after.usage.logins.is_empty());
    assert!(!after.needs.iter().any(|need| need.text.contains("Sign in")));
    assert!(after.models.is_empty());
    assert!(after.choices.instead.is_none() && after.choices.recent.is_empty());
    let folder = home.to_str().unwrap().to_owned();
    for req in [
        HomeRequest::Run {
            client: Client::Codex,
            args: vec![],
            folder: folder.clone(),
        },
        HomeRequest::SetDefault {
            choice: ordinary.choices.default,
        },
        HomeRequest::AddLogin {
            client: Client::Codex,
        },
    ] {
        assert!(matches!(
            crate::home::carry_out(&state, req).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
    }
    assert!(begin(&state, session("a", "Review")).await.is_err());
    assert!(
        crate::home::missions::set_shepherd(&state, true)
            .await
            .is_err()
    );
    assert!(
        crate::home::missions::start(&state, "a".into(), "Review".into(), Some(folder))
            .await
            .is_err()
    );
    assert!(state.list_tasks().is_empty());
}

// [prompt.choice] [prompt.start] [sessions.reopen]
#[tokio::test]
async fn one_named_start_keeps_the_same_connection_across_a_lost_reply_and_a_reopen() {
    use vapor_proto::home::HomeRequest;
    let fake = FakeRex::new();
    let state = fake.daemon();
    let home = state.effective_home_dir();
    let selection = add_connection(&home, "payments", "Payments");
    let reader = state.clone();
    let screen = crate::blocking::run(move || crate::home::read(&reader))
        .await
        .unwrap();
    assert!(screen.usage.logins.is_empty());
    assert_eq!(
        screen.choices.connections.as_slice(),
        std::slice::from_ref(&selection)
    );
    let feed = serde_json::to_string(&screen).unwrap();
    assert!(!feed.contains("EXAMPLE_TEAM_KEY"));
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let id = "0123456789abcdef0123456789abcdef";
    let mut choice = Choice::on_connection(&screen.choices.connections[0]);
    let folder = home.join("app");
    fs::create_dir(&folder).unwrap();
    choice.folder = Some(folder.to_str().unwrap().into());
    let request = HomeRequest::Start {
        key: id.into(),
        prompt: "Review the change".into(),
        choice: choice.clone(),
        from: None,
        instead_of: None,
    };
    for _ in 0..2 {
        assert_eq!(
            crate::home::carry_out(&state, request.clone()).await,
            HomeReply::Started { id: id.into() }
        );
    }
    // A retry with this key cannot turn a connection into a subscription.
    assert!(
        begin(&state, session(id, "Review the change"))
            .await
            .is_err()
    );
    let mut changed = request.clone();
    if let HomeRequest::Start { choice, .. } = &mut changed {
        choice.login = Some("connection/payments/changed".into());
    }
    assert!(matches!(
        crate::home::carry_out(&state, changed).await,
        HomeReply::Refused {
            why: Refusal::Changed,
            ..
        }
    ));
    let mut task = state.get_task(id).unwrap();
    assert_eq!(task.facets[CONNECTION_FACET], json!(selection));
    assert_eq!(
        task.facets[FOLDER_FACET],
        vapor_providers::trail::profile_key(&folder).unwrap()
    );
    assert_eq!(task.provider, ProviderKind::Codex);
    assert_eq!(task.model.as_deref(), Some("code-eu"));
    assert!(task.account_id.is_none() && !task.facets.contains_key(FIRST_LOGIN));
    assert!(Started::of(&task).is_none());
    assert!(!json!(task).to_string().contains("EXAMPLE_TEAM_KEY"));
    let asked = rex.lock().unwrap().clone();
    let [pane] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    let command = pane["command"].as_array().unwrap();
    assert_eq!(
        command[command.len() - 3..],
        ["connection-wrapper", "--task", id]
    );
    assert!(!pane["command"].to_string().contains("payments"));

    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task.clone());
    assert_eq!(
        open(&state, id.into(), None).await.unwrap(),
        HomeReply::Draft {
            prompt: task.prompt.clone(),
            choice
        }
    );
    assert!(reopen(&state, id, "again", None).await.is_err());
    let native = "11111111-2222-4333-8444-555555555555";
    let space = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    // The same reopening path must also work for a session first registered
    // from a terminal, which has no opening key or pane of ours yet.
    task.origin = TaskOrigin::Terminal;
    task.rex_block = None;
    task.facets.remove(ONE_CLIENT);
    task.session_id = Some(vapor_proto::SessionId("first-wrapper".into()));
    task.account_id = Some(AccountId(selection.token()));
    task.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({
            "provider": "codex", "id": native, "account_id": selection.token(),
        }),
    );
    state.hold_tasks().upsert(task.clone());
    assert!(reopen(&state, id, "again", None).await.is_err());
    task.facets.insert(SPACE_FACET.into(), json!(space));
    for (facet, value) in [
        (SPACE_FACET, json!("../another")),
        (CONNECTION_FACET, json!({})),
        ("vapor.trigger", json!("background")),
        (
            NATIVE_SESSION_FACET,
            json!({"provider": "codex", "id":native, "account_id":"codex:a"}),
        ),
    ] {
        let mut damaged = task.clone();
        damaged.facets.insert(facet.into(), value);
        state.hold_tasks().upsert(damaged);
        assert!(reopen(&state, id, "again", None).await.is_err());
    }
    state.hold_tasks().upsert(task);
    let original = home.join("original");
    fs::rename(&folder, &original).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(reopen(&state, id, "again", None).await.is_err());
    fs::remove_dir(&folder).unwrap();
    fs::rename(&original, &folder).unwrap();
    assert!(
        reopen(&state, id, "again", Some("Repeat".into()))
            .await
            .is_err()
    );
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    assert_eq!(reopen(&state, id, "again", None).await.unwrap(), id);
    let task = state.get_task(id).unwrap();
    assert_eq!(
        task.facets[RESUME_FACET],
        json!({"id": native, "account_id": selection.token()})
    );
    assert_eq!(task.facets[CONNECTION_FACET], json!(selection));
    assert_eq!(task.facets[SPACE_FACET], space);
    // The second wrapper failed before attaching. A lost reply to the original
    // start can arrive even here, after the first paid turn has ended.
    state.task_launch_failed(id.into()).await.unwrap();
    let failed = state.get_task(id).unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(failed.origin, TaskOrigin::Terminal);
    assert!(failed.session_id.is_none());
    assert_eq!(
        crate::home::carry_out(&state, request).await,
        HomeReply::Started { id: id.into() }
    );
    assert!(
        begin(&state, session(id, "Review the change"))
            .await
            .is_err()
    );
    let after = state.get_task(id).unwrap();
    assert_eq!(after.facets[NATIVE_SESSION_FACET]["id"], native);
    assert_eq!(after.facets[SPACE_FACET], space);
    assert_eq!(after, failed);
    let asked = rex.lock().unwrap().clone();
    let [_, again] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    let command = again["command"].as_array().unwrap();
    assert_eq!(
        command[command.len() - 3..],
        ["connection-wrapper", "--task", id]
    );
}

// [sessions.reopen]
#[tokio::test]
async fn a_lost_terminal_connection_resumes_only_its_unique_idle_conversation() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let home = state.effective_home_dir();
    let selected = add_connection(&home, "payments", "Payments");
    let bound = vapor_providers::connections::list(&home).unwrap().remove(0);
    let space = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let native = "11111111-2222-4333-8444-555555555555";
    let profile = vapor_providers::connection_launch::client_home(&home, &bound.connection, space);
    let sessions = profile.join("sessions");
    vapor_os::private_file::create_dir(&sessions, true).unwrap();
    let mut task = working(&state);
    task.origin = TaskOrigin::Terminal;
    task.state = TaskState::Failed;
    task.prompt.clear();
    task.cwd = home.to_str().unwrap().into();
    task.rex_block = None;
    task.pid = None;
    task.account_id = Some(AccountId(selected.token()));
    task.facets.remove(NATIVE_SESSION_FACET);
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    task.facets.insert(CONNECTION_FACET.into(), json!(selected));
    task.facets.insert(SPACE_FACET.into(), json!(space));
    task.facets.insert(
        FOLDER_FACET.into(),
        json!(vapor_providers::trail::profile_key(&home).unwrap()),
    );
    state.hold_tasks().upsert(task.clone());
    let mut layout = groups();
    layout[0]["tabs"][0]["panes"][0]["block"] = json!("b-new");
    let rex = fake.serve(layout, willing);
    until(&state, Rex::Connected).await;
    let closed = crate::home::sessions::find_closed(&state, String::new())
        .await
        .unwrap();
    assert!(
        matches!(closed, HomeReply::Found {sessions, ..} if sessions.iter().any(|s| s.id == "one"))
    );
    assert!(resume(&state, "one").await.is_err());
    let write = |file: &str, id: &str| {
        let record =
            json!({"type":"session_meta","payload":{"id":id,"cwd":task.cwd,"source":"cli"}});
        fs::write(sessions.join(file), record.to_string()).unwrap();
    };
    write("first.jsonl", native);
    write("second.jsonl", space);
    assert!(open(&state, "one".into(), None).await.is_err());
    fs::remove_file(sessions.join("second.jsonl")).unwrap();
    let mut other = task.clone();
    other.id = "another".into();
    other.session_id = Some(vapor_proto::SessionId("another-wrapper".into()));
    other.state = TaskState::Working;
    other.facets.remove(LOST_FACET);
    state.hold_tasks().upsert(other.clone());
    assert!(resume(&state, "one").await.is_err());
    other.state = TaskState::Exited;
    state.hold_tasks().upsert(other);
    assert!(reopen(&state, "one", "automatic", None).await.is_err());
    assert_eq!(state.get_task("one").unwrap(), task);
    assert!(opens(&rex.lock().unwrap()).is_empty());
    assert_eq!(
        open(&state, "one".into(), Some("b-2".into()))
            .await
            .unwrap(),
        HomeReply::Done
    );
    let resumed = state.get_task("one").unwrap();
    assert_eq!(resumed.facets[NATIVE_SESSION_FACET]["id"], native);
    assert_eq!(
        resumed.facets[RESUME_FACET],
        json!({"id":native,"account_id":selected.token()})
    );
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

// [prompt.choice]
#[tokio::test]
async fn a_binding_or_payer_change_blocks_the_old_choice_even_with_subscription_room() {
    use vapor_providers::connections::{Edit, edit};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    let selection = add_connection(&home, "work", "Tools");
    let other = add_connection(&home, "other", "Reports");
    let path = home.join("app");
    let nested = path.join("tests");
    fs::create_dir_all(&nested).unwrap();
    let folder = nested.to_str().unwrap().to_owned();
    edit(
        &home,
        Edit::Bind {
            id: selection.id.clone(),
            path: path.clone(),
        },
    )
    .unwrap();
    let key = "0123456789abcdef0123456789abcdef";
    let try_start = async |mut choice: Choice| {
        choice.folder = Some(folder.clone());
        start(
            &state,
            key.into(),
            "Review".into(),
            choice,
            None,
            None,
            None,
        )
        .await
    };
    let named = Choice::on_connection(&selection);
    let wrong_client = Choice {
        target: Target::Connection(Client::Claude),
        ..named.clone()
    };
    for refused in [
        Choice::on_connection(&other),
        wrong_client,
        Choice {
            login: None,
            ..named.clone()
        },
        Choice {
            ultra: true,
            ..named.clone()
        },
        Choice {
            effort: Some(Effort::High),
            ..named.clone()
        },
        Choice {
            target: Target::Model(Family::Opus),
            ..named.clone()
        },
        vapor_proto::home::Home::empty().choices.default,
    ] {
        assert!(try_start(refused).await.is_err());
    }
    assert!(models::set_default(&state, named.clone()).await.is_err());
    assert!(
        start(
            &state,
            key.into(),
            "Review".into(),
            named.clone(),
            None,
            None,
            None
        )
        .await
        .is_err(),
        "a connection must name the folder that was visible at Enter"
    );
    assert!(
        begin(
            &state,
            NewSession {
                folder: folder.clone(),
                ..session("work", "Review")
            }
        )
        .await
        .is_err()
    );
    assert!(state.get_task(key).is_none());
    assert!(opens(&rex.lock().unwrap()).is_empty());
    // The binding changed after this subscription session ended. Validate it
    // before even asking the shell that replaced the session to leave.
    let mut old = working(&state);
    old.state = TaskState::Exited;
    old.cwd = folder.clone();
    old.facets.insert(ONE_CLIENT.into(), true.into());
    state.hold_tasks().upsert(old.clone());
    assert!(matches!(
        reopen(&state, "one", "again", None).await,
        Err(No(Refusal::Changed, _))
    ));
    assert!(
        !rex.lock()
            .unwrap()
            .iter()
            .any(|ask| ask["run"] == "look" || ask["run"] == "leave")
    );
    edit(&home, Edit::Unbind(path)).unwrap();
    edit(&home, Edit::Remove(selection.id.clone())).unwrap();
    add_connection(&home, "work", "New payer");
    let request = vapor_proto::home::HomeRequest::Start {
        key: key.into(),
        prompt: "Review".into(),
        choice: Choice {
            folder: Some(folder.clone()),
            ..named
        },
        from: None,
        instead_of: None,
    };
    assert!(matches!(
        crate::home::carry_out(&state, request).await,
        HomeReply::Refused {
            why: Refusal::Changed,
            ..
        }
    ));
    assert!(state.get_task(key).is_none());
    old.account_id = Some(AccountId(selection.token()));
    old.facets.insert(CONNECTION_FACET.into(), json!(selection));
    old.facets.insert(
        FOLDER_FACET.into(),
        json!(vapor_providers::trail::profile_key(&nested).unwrap()),
    );
    old.facets.insert(
        SPACE_FACET.into(),
        json!("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
    );
    old.facets.insert(NATIVE_SESSION_FACET.into(), json!({
        "provider": "codex", "id": "11111111-2222-4333-8444-555555555555", "account_id": selection.token()
    }));
    state.hold_tasks().upsert(old);
    assert!(reopen(&state, "one", "again", None).await.is_err());
    assert!(opens(&rex.lock().unwrap()).is_empty());
}

#[tokio::test]
async fn a_start_opens_one_pane_however_often_its_key_comes() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let db = state.vapor_store().unwrap();
    let rex = fake.serve(groups(), move |ask| {
        if ask["run"] == "open" {
            // A start that is cut off here has to stay in the list.
            let id = ask["key"].as_str().unwrap();
            assert!(db.get_task(id).unwrap().is_some());
        }
        willing(ask)
    });
    until(&state, Rex::Connected).await;
    let new = || session("a/key", "Fix the build. The key is in the vault.");
    let (one, two) = tokio::join!(begin(&state, new()), begin(&state, new()));
    let id = one.unwrap();
    assert_eq!(two.unwrap(), id);
    // A retry after a policy edit confirms an accepted start without trying again.
    state.connections_only_for_test(true);
    assert_eq!(begin(&state, new()).await.unwrap(), id);

    let task = state.get_task(&id).unwrap();
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!(task.provider, ProviderKind::Claude);
    assert_eq!(task.prompt, "Fix the build. The key is in the vault.");
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    let started = Started::of(&task).unwrap();
    assert_eq!(
        (started.family, started.effort),
        (Family::Fable, Some(Effort::High))
    );
    let stored = state.vapor_store().unwrap().get_task(&id).unwrap();
    assert_eq!(stored.unwrap().rex_block, task.rex_block);

    let asked = rex.lock().unwrap().clone();
    let [open] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(open["group"], "made-Sessions");
    assert_eq!(open["folder"], "/");
    let command: Vec<_> = open["command"].as_array().unwrap().iter().collect();
    // Every user of this Mac can read the arguments of a process.
    assert!(!open["command"].to_string().contains("build"), "{open}");
    assert_eq!(
        command[command.len() - 4].as_str(),
        state.effective_home_dir().join("vapor").to_str()
    );
    assert_eq!(command[command.len() - 3..], ["claude", "--task", &*id]);
}

#[tokio::test]
async fn a_start_that_rex_refused_can_change_before_the_next_try() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut tries = 0;
    let rex = fake.serve(groups(), move |ask| {
        tries += usize::from(ask["run"] == "open");
        match ask["run"].as_str() {
            Some("open") if tries == 1 => Some(serde_json::json!({"no": "code=bad_request"})),
            _ => willing(ask),
        }
    });
    until(&state, Rex::Connected).await;
    let no = begin(&state, session("key", "Fix the bild"))
        .await
        .unwrap_err();
    assert_eq!(no.0, Refusal::Rex);
    assert_eq!(state.get_task("key").unwrap().state, TaskState::Failed);

    let codex = NewSession {
        family: Family::Terra,
        ..session("key", "Fix the build")
    };
    assert_eq!(begin(&state, codex).await.unwrap(), "key");
    let task = state.get_task("key").unwrap();
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!(task.prompt, "Fix the build");
    assert_eq!(task.provider, ProviderKind::Codex);
    assert_eq!(opens(&rex.lock().unwrap()).len(), 2);
}

/// Signal when the wrapper gets --version, even while the test holds the session lock.
fn watch_version(state: &DaemonState) -> impl Future<Output = ()> {
    let home = state.effective_home_dir();
    let check = format!(
        "#!/bin/sh\ntest \"$1\" = --version || exit 1\n: > \"$0.checked\"\necho vapor {}\n",
        env!("CARGO_PKG_VERSION")
    );
    vapor_test_support::write_ready_script(home.join("vapor"), &check, 0o755);
    let checked = home.join("vapor.checked");
    async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !checked.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the version check waited for the lock");
    }
}

#[tokio::test]
async fn checking_the_wrapper_does_not_need_the_session_lock() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let checked = watch_version(&state);
    let turn = state.session_turn().lock().await;
    let start = begin(&state, session("one", "Fix the build"));
    tokio::pin!(start);
    tokio::select! {
        result = &mut start => panic!("started without the lock: {result:?}"),
        () = checked => {}
    }
    assert!(opens(&rex.lock().unwrap()).is_empty());
    drop(turn);
    start.await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

#[tokio::test]
async fn an_older_wrapper_never_receives_a_choice() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let program = state.effective_home_dir().join("vapor");
    vapor_test_support::write_ready_script(&program, "#!/bin/sh\necho vapor 0.0.1\n", 0o755);
    for help in ["vapor daemon restart", "vapor update"] {
        let no = begin(&state, session("key", "Fix the build"))
            .await
            .unwrap_err();
        assert!(no.1.contains(help), "{no:?}");
        assert!(state.get_task("key").is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        if program.exists() {
            fs::remove_file(&program).unwrap();
        }
    }
}

#[tokio::test]
async fn a_start_that_cant_work_leaves_nothing_behind() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let nowhere = NewSession {
        folder: "/no/such/folder".into(),
        ..session("one", "Fix the build")
    };
    let relative = NewSession {
        folder: "src".into(),
        ..session("two", "Fix the build")
    };
    for (new, words) in [
        (nowhere, "There is no folder /no/such/folder."),
        (relative, "There is no folder src."),
        (session("three", " \n"), "Type a prompt first."),
    ] {
        let id = new.key.clone();
        let no = begin(&state, new).await.unwrap_err();
        assert_eq!(no, No::new(Refusal::Failed, words));
        assert_eq!(state.get_task(&id), None);
    }
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_mission_opens_its_sessions_in_a_group_of_their_own() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let new = NewSession {
        title: Some("Keep the build green".into()),
        mission: Some(("mission-1".into(), Role::Chat)),
        ..session("mission-1-chat", "You are the chat of a mission.")
    };
    // `short_name` reads the mission's ID and the name from the session's ID.
    assert_eq!(begin(&state, new).await.unwrap(), "mission-1-chat");
    let task = state.get_task("mission-1-chat").unwrap();
    assert_eq!(mission_of(&task), Some(("mission-1", Role::Chat)));
    assert_eq!(task.title, "Keep the build green");
    let asked = rex.lock().unwrap().clone();
    assert_eq!(opens(&asked)[0]["group"], "made-Missions");
}

#[tokio::test]
async fn a_mission_worker_keeps_its_missions_folder_across_reopen() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("app-m1-w1");
    std::fs::create_dir_all(&worktree).unwrap();
    let new = NewSession {
        title: Some("w1: Refresh data".into()),
        folder: worktree.to_string_lossy().into_owned(),
        mission_folder: Some("/src/app".into()),
        mission: Some(("m-1".into(), Role::Worker)),
        ..session("m-1-w1", "Refresh benchmarks.")
    };
    assert_eq!(begin(&state, new).await.unwrap(), "m-1-w1");
    let task = state.get_task("m-1-w1").unwrap();
    assert_eq!(mission_of(&task), Some(("m-1", Role::Worker)));
    assert_eq!(
        vapor_proto::missions::mission_folder(&task),
        Some("/src/app")
    );
    let mut reopened = task.clone();
    open_again(&mut reopened, "m-1-w1-2", Some("Continue.".into()));
    assert_eq!(
        vapor_proto::missions::mission_folder(&reopened),
        Some("/src/app")
    );
}

#[tokio::test]
async fn reopening_a_legacy_mission_worktree_worker_backfills_its_missions_folder() {
    use vapor_proto::missions::Author;
    use vapor_store::missions::NewMission;

    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("app");
    let wt_git = repo.join(".git/worktrees/app-w1");
    let worktree = dir.path().join("worktrees/app-w1");
    fs::create_dir_all(&wt_git).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", wt_git.display()),
    )
    .unwrap();
    fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    fs::write(
        wt_git.join("gitdir"),
        format!("{}\n", worktree.join(".git").display()),
    )
    .unwrap();

    // A fake worktree whose `.git` points at the repo without a matching back-pointer must not
    // inherit the mission's repository trust.
    let spoofed = dir.path().join("spoofed");
    fs::create_dir_all(&spoofed).unwrap();
    fs::write(
        spoofed.join(".git"),
        format!("gitdir: {}\n", wt_git.display()),
    )
    .unwrap();

    let mission_folder = repo.to_string_lossy().into_owned();
    // [approvals.judge] The mission can have a linked worktree of its own.
    let sibling = dir.path().join("mission");
    let entry = repo.join(".git/worktrees/mission");
    fs::create_dir_all(sibling.join("sub")).unwrap();
    fs::create_dir_all(&entry).unwrap();
    fs::write(
        sibling.join(".git"),
        format!("gitdir: {}\n", entry.display()),
    )
    .unwrap();
    fs::write(entry.join("commondir"), "../..\n").unwrap();
    fs::write(
        entry.join("gitdir"),
        format!("{}\n", sibling.join(".git").display()),
    )
    .unwrap();
    let cwd = &worktree.to_string_lossy();
    assert!(is_linked_worktree_of(cwd, &sibling.to_string_lossy()));
    assert!(!is_linked_worktree_of(
        cwd,
        &sibling.join("sub").to_string_lossy()
    ));
    assert!(!is_linked_worktree_of(cwd, &spoofed.to_string_lossy()));
    assert!(!is_linked_worktree_of(cwd, cwd));
    let db = state.vapor_store().unwrap();
    let (mission, _) = db
        .create_mission(
            &NewMission {
                key: "legacy-wt".into(),
                title: "Keep data fresh".into(),
                brief: "Refresh benchmarks.".into(),
                folder: mission_folder.clone(),
                by: Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap();

    // Legacy worker created before `vapor.mission.folder` existed.
    let legacy = NewSession {
        title: Some("w1: Refresh data".into()),
        folder: worktree.to_string_lossy().into_owned(),
        mission_folder: None,
        mission: Some((mission.id.clone(), Role::Worker)),
        ..session("legacy-w1", "Refresh benchmarks.")
    };
    assert_eq!(begin(&state, legacy).await.unwrap(), "legacy-w1");
    state
        .change_session("legacy-w1", |task| {
            task.state = TaskState::Exited;
            task.facets.insert(ENDED.into(), json!(Ended::Exited));
        })
        .await;
    assert_eq!(
        vapor_proto::missions::mission_folder(&state.get_task("legacy-w1").unwrap()),
        None
    );

    assert_eq!(
        reopen(&state, "legacy-w1", "legacy-w1-2", Some("Continue.".into()))
            .await
            .unwrap(),
        "legacy-w1"
    );
    let reopened = state.get_task("legacy-w1").unwrap();
    assert_eq!(
        vapor_proto::missions::mission_folder(&reopened),
        Some(mission_folder.as_str())
    );

    // Spoofed one-way `.git` directory must stay without `mission_folder`.
    let bad = NewSession {
        title: Some("w2: Spoofed".into()),
        folder: spoofed.to_string_lossy().into_owned(),
        mission_folder: None,
        mission: Some((mission.id.clone(), Role::Worker)),
        ..session("legacy-w2", "Refresh benchmarks.")
    };
    assert_eq!(begin(&state, bad).await.unwrap(), "legacy-w2");
    state
        .change_session("legacy-w2", |task| {
            task.state = TaskState::Exited;
            task.facets.insert(ENDED.into(), json!(Ended::Exited));
        })
        .await;
    assert_eq!(
        reopen(&state, "legacy-w2", "legacy-w2-2", Some("Continue.".into()))
            .await
            .unwrap(),
        "legacy-w2"
    );
    let reopened_bad = state.get_task("legacy-w2").unwrap();
    assert_eq!(vapor_proto::missions::mission_folder(&reopened_bad), None);

    // A plain worker running directly in the mission's folder stays without `mission_folder`.
    let plain = NewSession {
        title: Some("w3: In place".into()),
        folder: mission_folder.clone(),
        mission_folder: None,
        mission: Some((mission.id.clone(), Role::Worker)),
        ..session("legacy-w3", "Refresh benchmarks.")
    };
    assert_eq!(begin(&state, plain).await.unwrap(), "legacy-w3");
    state
        .change_session("legacy-w3", |task| {
            task.state = TaskState::Exited;
            task.facets.insert(ENDED.into(), json!(Ended::Exited));
        })
        .await;
    assert_eq!(
        reopen(&state, "legacy-w3", "legacy-w3-2", Some("Continue.".into()))
            .await
            .unwrap(),
        "legacy-w3"
    );
    assert_eq!(
        vapor_proto::missions::mission_folder(&state.get_task("legacy-w3").unwrap()),
        None
    );

    // A linked worktree belonging to an unrelated repository must not receive the mission's folder.
    let other_repo = dir.path().join("other");
    let other_wt_git = other_repo.join(".git/worktrees/other-w4");
    let other_wt = dir.path().join("worktrees/other-w4");
    fs::create_dir_all(&other_wt_git).unwrap();
    fs::create_dir_all(&other_wt).unwrap();
    fs::write(
        other_wt.join(".git"),
        format!("gitdir: {}\n", other_wt_git.display()),
    )
    .unwrap();
    fs::write(other_wt_git.join("commondir"), "../..\n").unwrap();
    fs::write(
        other_wt_git.join("gitdir"),
        format!("{}\n", other_wt.join(".git").display()),
    )
    .unwrap();
    let unrelated = NewSession {
        title: Some("w4: Other repo".into()),
        folder: other_wt.to_string_lossy().into_owned(),
        mission_folder: None,
        mission: Some((mission.id.clone(), Role::Worker)),
        ..session("legacy-w4", "Refresh benchmarks.")
    };
    assert_eq!(begin(&state, unrelated).await.unwrap(), "legacy-w4");
    state
        .change_session("legacy-w4", |task| {
            task.state = TaskState::Exited;
            task.facets.insert(ENDED.into(), json!(Ended::Exited));
        })
        .await;
    assert_eq!(
        reopen(&state, "legacy-w4", "legacy-w4-2", Some("Continue.".into()))
            .await
            .unwrap(),
        "legacy-w4"
    );
    assert_eq!(
        vapor_proto::missions::mission_folder(&state.get_task("legacy-w4").unwrap()),
        None
    );

    // Lexical `..` escapes, symlink escapes out of the worktree, and relative paths must not
    // match, while a symlink pointing to the worktree or repository still matches.
    let outside = dir.path().join("outside");
    let sub = worktree.join("sub");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&sub).unwrap();
    let dotdot_escape = format!("{}/../../outside", sub.display());
    assert!(!is_linked_worktree_of(&dotdot_escape, &mission_folder));
    assert!(!is_linked_worktree_of("relative/worktree", &mission_folder));
    assert!(!is_linked_worktree_of(
        &worktree.to_string_lossy(),
        "relative/repo"
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let escape_link = worktree.join("escape");
        symlink(&outside, &escape_link).unwrap();
        assert!(!is_linked_worktree_of(
            &escape_link.to_string_lossy(),
            &mission_folder
        ));
        let worktree_link = dir.path().join("wt-link");
        let repo_link = dir.path().join("repo-link");
        symlink(&worktree, &worktree_link).unwrap();
        symlink(&repo, &repo_link).unwrap();
        assert!(is_linked_worktree_of(
            &worktree_link.to_string_lossy(),
            &repo_link.to_string_lossy()
        ));
    }
}

// [prompt.choice] Old screens can send an ID without opening search.
#[test]
fn deepseek_flash_is_refused_before_creating_a_session() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let mut new = session("key", "Fix the build");
    new.family = Family::OpenRouter;
    new.openrouter_model = Some(
        "deepseek/deepseek-v4.1-flash-1214"
            .to_owned()
            .try_into()
            .unwrap(),
    );
    assert!(record(&state, "one".into(), new).is_err());
}

#[tokio::test]
async fn openrouter_keeps_the_chosen_model_in_the_task() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let profile = state
        .effective_home_dir()
        .join(".local/share/vapor-opencode");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join("allowance.json"),
        r#"{"connection":{"kind":"test"}}"#,
    )
    .unwrap();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let id = "0123456789abcdef0123456789abcdef";
    let request = serde_json::from_value(json!({
        "do":"start", "key":id, "prompt":"Look around",
        "choice":{"target":{"model":"openrouter"}, "openrouter_model":"lab/coder", "folder":"/"}
    }))
    .unwrap();
    assert_eq!(
        crate::home::carry_out(&state, request).await,
        HomeReply::Started { id: id.into() }
    );
    let task = state.get_task(id).unwrap();
    assert_eq!(
        Started::of(&task).unwrap().release.as_deref(),
        Some("lab/coder")
    );
    assert_eq!(task.prompt, "Look around");
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

#[tokio::test]
async fn the_screen_hears_the_new_session() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let ask = async |key: &str| {
        let choice = Choice {
            openrouter_model: None,
            target: vapor_proto::home::Target::Model(Family::Fable),
            effort: None,
            ultra: false,
            folder: Some("/".into()),
            login: None,
        };
        let prompt = "Look around".into();
        start(&state, key.into(), prompt, choice, None, None, None).await
    };
    let id = "0123456789abcdef0123456789abcdef";
    let started = HomeReply::Started { id: id.into() };
    assert_eq!(ask(id).await.unwrap(), started);
    // Only the sessions of a mission have readable IDs.
    for key in [
        "m-12345678-w1",
        "",
        &id[1..],
        &format!("{id}0"),
        &id.replace('a', "g"),
    ] {
        assert_eq!(ask(key).await.unwrap_err().0, Refusal::Failed);
        assert_eq!(state.get_task(key), None);
    }
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

#[tokio::test]
async fn a_start_without_a_login_leaves_its_key_free() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let no = begin(&state, session("key", "Fix the build")).await;
    assert_eq!(no.unwrap_err().0, Refusal::SignedOut);
    assert_eq!(state.get_task("key"), None);
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_start_on_a_chosen_login_never_becomes_one_on_another() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let on = |login: &str| NewSession {
        login: Some(login.into()),
        ..session(&login.replace(':', "-"), "Fix the build")
    };
    // The other login has room for it, and it isn't the one that the person chose.
    let no = begin(&state, on("claude:gone")).await.unwrap_err();
    assert_eq!(no.0, Refusal::Gone);
    assert!(rex.lock().unwrap().is_empty());
    assert_eq!(state.get_task("claude-gone"), None);

    assert_eq!(begin(&state, on("claude:a")).await.unwrap(), "claude-a");
    let mut task = state.get_task("claude-a").unwrap();
    assert_eq!(task.facets[FIRST_LOGIN], "claude:a");
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);

    // It never got a conversation, so it comes back as a prompt for the same login.
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task);
    let HomeReply::Draft { choice, .. } = open(&state, "claude-a".into(), None).await.unwrap()
    else {
        panic!("expected the prompt")
    };
    assert_eq!(choice.login.as_deref(), Some("claude:a"));
}

// [prompt.default]
#[tokio::test]
async fn another_model_starts_for_the_default_only_as_the_person_saw_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeRex::new();
    // It has to keep the recent choices.
    let pool = Some(dir.path().join("pool.json"));
    let state = fake.give(DaemonState::new(Default::default(), pool, None));
    let state = with_logins(state).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let week = async |login: &str, used: u16| {
        let mut row = state.accounts().await;
        row.retain(|row| row.id.0 == login);
        let mut row = row.remove(0);
        let now = DaemonState::now_secs();
        row.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: now,
            weekly: Some(vapor_proto::QuotaWindow {
                used: vapor_proto::BasisPoints(used),
                resets_at_secs: Some(now + 90_000),
                window_secs: 604_800,
            }),
            ..Default::default()
        });
        state.upsert_account(row).await.unwrap();
    };
    let choice = |family, effort| Choice {
        openrouter_model: None,
        target: Target::Model(family),
        effort: Some(effort),
        ultra: false,
        folder: Some("/".into()),
        login: None,
    };
    let opus = choice(Family::Opus, Effort::Max);
    let ask = async |key: char, runs: Choice| {
        let key = String::from(key).repeat(32);
        let default = Some(opus.clone());
        let prompt = "Fix the build".into();
        let reply = start(&state, key.clone(), prompt, runs, None, default, None).await;
        (reply.map(|_| ()), state.get_task(&key))
    };
    let changed = |say: &str| Err(No::new(Refusal::Changed, say));
    week("claude:a", 4_000).await;
    week("codex:a", 4_000).await;
    let again = "Opus has room again. Press Enter to start it.";
    let astra = choice(Family::Astra, Effort::Max);
    assert_eq!(ask('a', astra.clone()).await, (changed(again), None));

    // Something else than what the person saw would start.
    week("claude:a", 10_000).await;
    let other = "What stands in for Opus has changed. Check it before you press Enter.";
    for runs in [
        choice(Family::Astra, Effort::High),
        choice(Family::Neon, Effort::Xhigh),
    ] {
        assert_eq!(ask('b', runs).await, (changed(other), None));
    }
    assert!(rex.lock().unwrap().is_empty());

    // It stays a session of Opus, and begins on the other client.
    let (reply, task) = ask('c', astra.clone()).await;
    assert_eq!(reply, Ok(()));
    let mut task = task.unwrap();
    let wish = Started::of(&task).unwrap();
    assert_eq!(
        (wish.family, wish.effort),
        (Family::Opus, Some(Effort::Max))
    );
    assert_eq!(task.provider, ProviderKind::Claude);
    assert_eq!(task.facets[FIRST_LOGIN], "codex:a");
    assert_eq!(task.facets[ONE_CLIENT], false);
    assert!(opened_here(&task));
    check_stand_in_preview(&state, &task.id);
    let recent = &models::choices(&state).recent;
    assert!(vapor_core::choice::same(&recent[0], &opus), "{recent:?}");
    assert_eq!(recent.len(), 1);

    // It never got a conversation. Then the prompt asks for the default again.
    task.state = TaskState::Exited;
    let id = task.id.clone();
    state.hold_tasks().upsert(task);
    let HomeReply::Draft { choice: draft, .. } = open(&state, id, None).await.unwrap() else {
        panic!("expected the prompt")
    };
    assert!(vapor_core::choice::same(&draft, &opus), "{draft:?}");

    week("codex:a", 10_000).await;
    assert_eq!(ask('d', astra).await, (changed(other), None));

    // In the other direction, Codex's persistent mode must not follow the session to Opus.
    week("claude:a", 4_000).await;
    let default = Some(choice(Family::Astra, Effort::Persistent));
    let prompt = "Review the build".into();
    let key = "e".repeat(32);
    start(&state, key.clone(), prompt, opus, None, default, None)
        .await
        .unwrap();
    let row = crate::home::sessions::read(&state, &[]).1.pop().unwrap();
    assert_eq!(row.id, key);
    assert_eq!(
        (row.client, row.family, row.effort),
        (Client::Claude, Some(Family::Opus), Some(Effort::Max))
    );
}

// [sessions.live] [sessions.options]
fn check_stand_in_preview(state: &DaemonState, id: &str) {
    use vapor_proto::dispatch::Launched;
    use vapor_proto::{AttachTaskRequest, SessionId};

    // The pane can outlive a restart between dispatch and the first registration.
    let next = state.restarted();
    next.reload_tasks();
    let row = |state| crate::home::sessions::read(state, &[]).1.pop().unwrap();
    let first = row(state);
    let identity = |s: &vapor_proto::home::Session| (s.client, s.family, s.effort, s.ultra);
    let astra = (Client::Codex, Some(Family::Astra), Some(Effort::Max), false);
    assert_eq!(identity(&first), astra);
    assert_eq!((first.login, first.launch), (None, None));
    assert_eq!(identity(&row(&next)), astra);

    // The wrapper registers the login before it reports what the client ran.
    let register = |provider, login: &str, launch| {
        let request = AttachTaskRequest {
            pid: 1,
            host_id: None,
            session_id: SessionId("first".into()),
            account_id: AccountId(login.into()),
            rex_block: None,
            native_session_id: None,
        };
        next.hold_tasks()
            .attach_registered(id, &request, None, Some((provider, None)), 30, launch)
            .unwrap();
        row(&next)
    };
    let claimed = register(ProviderKind::Codex, "codex:a", None);
    assert_eq!(identity(&claimed), astra);
    assert_eq!(claimed.login.as_deref(), Some("codex:a"));
    assert_eq!(claimed.launch, None);

    let ran = Launched {
        client: Client::Codex,
        model: "gpt-6.2-sol".into(),
        effort: Some(Effort::High),
        changed: true,
    };
    let actual = register(ProviderKind::Codex, "codex:a", Some(&ran));
    assert_eq!(
        identity(&actual),
        (Client::Codex, Some(Family::Sol), Some(Effort::High), false)
    );
    assert_eq!(actual.launch.as_ref(), Some(&ran));

    // A different login can win before the client starts, even on the same client.
    next.reload_tasks();
    let unknown = register(ProviderKind::Codex, "codex:b", None);
    assert_eq!((unknown.client, unknown.family), (Client::Codex, None));
    next.reload_tasks();
    let other = register(ProviderKind::Claude, "claude:a", None);
    assert_eq!(
        (other.client, other.family),
        (Client::Claude, Some(Family::Opus))
    );

    let mut reopened = next.get_task(id).unwrap();
    open_again(&mut reopened, "second", None);
    assert!(!reopened.facets.contains_key(crate::tasks::STAND_IN));
    next.hold_tasks().upsert(reopened);
    assert_eq!(identity(&row(&next)), identity(&other));
}

#[tokio::test]
async fn a_start_goes_on_when_nobody_waits_for_it() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut events = state.subscribe();
    tokio::select! {
        biased;
        _ = begin(&state, session("key", "Fix the build")) => panic!("it didn't wait for Rex"),
        () = std::future::ready(()) => {}
    }
    loop {
        if let PoolEvent::TaskUpdated(task) = events.recv().await.unwrap()
            && task.rex_block.as_deref() == Some("b-new")
        {
            break;
        }
    }
}

/// A session with a conversation, in the pane `b-2` of the group `Work`.
fn working(state: &DaemonState) -> TaskRecord {
    let task: TaskRecord = serde_json::from_value(json!({
        "id": "one", "prompt": "Fix the build", "title": "Fix the build", "provider": "codex",
        "cwd": "/", "project": "/", "rex_session": "s-1", "rex_block": "b-2", "pid": 1234,
        "session_id": "vapor-1", "account_id": "codex:b", "state": "working", "headline": "",
        "created_at_secs": 1, "updated_at_secs": 1, "host_id": state.host_id(),
        "origin": "dispatch",
        "facets": {NATIVE_SESSION_FACET: {
            "provider": "codex", "id": "conversation", "account_id": "codex:a",
        }},
    }))
    .unwrap();
    state.hold_tasks().upsert(task.clone());
    task
}

#[tokio::test]
async fn opening_a_session_jumps_to_its_pane() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    working(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    state.connections_only_for_test(true);
    let reply = open(&state, "one".into(), Some("b-1".into())).await;
    assert_eq!(reply.unwrap(), HomeReply::Done);
    let asked = rex.lock().unwrap().clone();
    assert_eq!(
        (&asked[0]["run"], &asked[0]["block"]),
        (&json!("focus"), &json!("b-2"))
    );
    assert_eq!(asked.len(), 1);
    let no = open(&state, "two".into(), None).await.unwrap_err();
    assert_eq!(no, unknown());
}

#[tokio::test]
async fn a_new_sessions_first_open_waits_for_its_pane_in_the_layout() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.facets.insert(ONE_CLIENT.into(), true.into());
    state.hold_tasks().upsert(task);
    let mut before = groups();
    before[0]["tabs"].as_array_mut().unwrap().pop();
    let rex = fake.serve(before, |_| Some(json!({"done": {"shown": true}})));
    until(&state, Rex::Connected).await;
    let opening = open(&state, "one".into(), None);
    tokio::pin!(opening);
    tokio::select! {
        biased;
        result = &mut opening => panic!("opened without a layout: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    assert!(rex.lock().unwrap().is_empty());
    fake.say(&json!({"layout": {"groups": groups()}}).to_string());
    assert_eq!(opening.await.unwrap(), HomeReply::Done);
    let asked = rex.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["run"], "focus");
    assert_eq!(asked[0]["block"], "b-2");
    assert_eq!(asked[0]["show"], true);
}

#[tokio::test]
async fn a_reopen_without_a_seen_pane_never_claims_a_jump() {
    for replied in [false, true] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.state = TaskState::Exited;
        state.hold_tasks().upsert(task);
        let rex = fake.serve(groups(), move |ask| {
            if ask["run"] == "open" {
                return replied.then(|| json!({"done": {"group": "s-1", "block": "b-2"}}));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        let no = open(&state, "one".into(), None).await.unwrap_err();
        assert!(
            no.1.starts_with(if replied { BACKGROUND } else { UNCLEAR }),
            "{no:?}"
        );
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    }
}

#[tokio::test]
async fn a_session_outside_rex_says_so() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let task = working(&state);
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "one", 1234));
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    for block in [None, Some("b-9".to_owned())] {
        let mut task = task.clone();
        task.rex_block = block;
        state.hold_tasks().upsert(task);
        let no = open(&state, "one".into(), None).await.unwrap_err();
        assert_eq!(no, outside());
        // Its client goes on, so Vapor must not call it closed.
        assert_eq!(close(&state, "one").await, Err(outside()));
        assert_eq!(ended(&state.get_task("one").unwrap()), None);
    }
}

#[tokio::test]
async fn a_failed_reopen_keeps_the_record_and_checkpoint_for_retry() {
    use vapor_providers::rex_recovery::{Checkpoint, Recovery, reference};

    let dir = tempfile::tempdir().unwrap();
    let fake = FakeRex::new();
    let pool = Some(dir.path().join("pool.json"));
    let state = fake.give(DaemonState::new(Default::default(), pool, None));
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut task = working(&state);
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    let conversation = "11111111-2222-4333-8444-555555555555";
    let native = task.facets.get_mut(NATIVE_SESSION_FACET).unwrap();
    native["id"] = json!(conversation);
    native["account_id"] = json!(task.account_id);
    state.hold_tasks().upsert(task.clone());
    state.persist_tasks().await.unwrap();

    let files = Recovery::new(&state.effective_home_dir());
    files.configure(Some(true)).unwrap();
    let run: Checkpoint = serde_json::from_value(json!({
        "generation": files.settings().unwrap().generation, "host": state.host_id(),
        "session": task.session_id, "block": task.rex_block, "wrapper": task.pid,
        "wrapper_birth": "1", "child": i32::MAX, "child_birth": "1", "saved": 1,
        "cwd": task.cwd, "cwd_key": "", "account": task.account_id, "provider": task.provider,
        "profile_key": "", "conversation": conversation, "relative_file": "", "working": true,
        "options": {"mode": "plan", "permissions": "off", "native_review": false,
            "launch_questions": false, "retries": true, "followup": true, "primer": true},
    }))
    .unwrap();
    files.save(&run).unwrap();
    assert_eq!(state.saved_run(&task).await.as_ref(), Some(&run));
    let (closed, _) = super::super::sessions::search(&state, "");
    assert!(!closed[0].uses_current_settings);
    let key = reference(&run.session);
    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER refuse_reopen BEFORE INSERT ON core_tasks
         BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END",
    )
    .unwrap();
    let no = reopen(&state, "one", &key, None).await.unwrap_err();
    assert!(no.1.contains("couldn't save"), "{}", no.1);
    assert!(opens(&rex.lock().unwrap()).is_empty());
    assert_eq!(state.get_task("one").as_ref(), Some(&task));
    assert_eq!(db.get_task("one").unwrap().as_ref(), Some(&task));
    assert_eq!(files.get(&key).as_ref(), Some(&run));

    raw.execute_batch("DROP TRIGGER refuse_reopen").unwrap();
    reopen(&state, "one", &key, None).await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    assert_eq!(files.get(&key), None);
    let saved = db.get_task("one").unwrap().unwrap();
    assert_eq!(saved.facets[RESUME_FACET]["options"], json!(run.options));
}

#[tokio::test]
async fn an_opencode_draft_does_not_turn_off_help_in_another_client() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut old = session("one", "Fix the build");
    old.family = Family::Local;
    let mut old = record(&state, "one".into(), old).unwrap();
    old.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    let options = Options {
        permissions: "off".into(),
        ..Default::default()
    };
    old.facets.insert(OPTIONS.into(), json!(options));
    // OpenCode and Claude have the same provider in the store.
    let mut draft = record(&state, "two".into(), session("two", "Check")).unwrap();
    assert_eq!(draft.provider, old.provider);
    inherit_limits(&mut draft, &old);
    assert!(!draft.facets.contains_key(OPTIONS));
}

/// A later release can have saved more. The person's request starts all the same, with every
/// limit that this release can read.
#[tokio::test]
async fn an_unknown_option_does_not_stop_a_returned_request() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut old = record(&state, "one".into(), session("one", "Fix the build")).unwrap();
    old.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    let options = Options {
        mode: Some("plan".into()),
        permissions: "off".into(),
        ..Default::default()
    };
    let mut saved = json!(options);
    saved["colour"] = "green".into();
    old.facets.insert(OPTIONS.into(), saved);
    let mut draft = record(&state, "two".into(), session("two", "Check")).unwrap();
    inherit_limits(&mut draft, &old);
    assert_eq!(draft.facets[OPTIONS], json!(options));
    assert_eq!(draft.facets[LEFT_OUT], json!(["colour"]));
}

// [sessions.options] [approvals.off]
#[tokio::test]
async fn manual_sessions_keep_their_options_without_a_rex_checkpoint() {
    use vapor_providers::session_options::{FACET, LEFT_OUT};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let options = vapor_providers::rex_recovery::Options {
        permissions: "off".into(),
        model: Some("opus".into()),
        effort: Some("xhigh".into()),
        ..Default::default()
    };
    let request = vapor_proto::AdoptSessionRequest {
        session_id: vapor_proto::SessionId("wrapper".into()),
        pid: 0,
        host_id: None,
        provider: ProviderKind::Claude,
        account_id: AccountId("claude:a".into()),
        cwd: "/".into(),
        rex_block: None,
        rex_session: None,
        native_session_id: Some("11111111-2222-4333-8444-555555555555".into()),
    };
    let choice = Started {
        ultra: Some(false),
        ..Started::new(Family::Opus, Some(Effort::Xhigh))
    };
    let choices = Choices {
        connection: None,
        options: Some(Box::new(options.clone())),
        left_out: vec!["colour".into()],
        choice: Some(choice.clone()),
    };
    let mut task = state
        .adopt_with_options(request.clone(), choices)
        .await
        .unwrap();
    // A wrapper that says less takes nothing back.
    state.adopt_session(request).await.unwrap();
    let kept = state.get_task(&task.id).unwrap();
    assert_eq!(kept.facets[FACET], json!(options));
    assert_eq!(kept.facets[LEFT_OUT], json!(["colour"]));
    assert_eq!(Started::of(&kept).as_ref(), Some(&choice));
    assert!(Started::is_kept_up(&kept));
    let picked = super::super::sessions::started(&task).unwrap();
    assert_eq!(
        (picked.family, picked.effort),
        (Family::Opus, Some(Effort::Xhigh))
    );
    let mut draft = record(&state, "draft".into(), session("draft", "Check")).unwrap();
    inherit_limits(&mut draft, &task);
    assert_eq!(draft.facets[FACET]["permissions"], "off");
    assert!(draft.facets[FACET]["model"].is_null());
    assert_eq!(Started::of(&draft).unwrap().family, Family::Fable);
    for key in ["one", "two"] {
        task.state = TaskState::Exited;
        open_again(&mut task, key, None);
        assert_eq!(task.facets[RESUME_FACET]["options"], json!(options));
        assert_eq!(Started::of(&task).as_ref(), Some(&choice));
        assert!(Started::is_kept_up(&task));
        task.session_id = Some(vapor_proto::SessionId(key.into()));
    }
}

// [sessions.reopen] A wrapper can register the replacement before or after
// the switch receipt. Neither registration path should lose the conversation.
#[tokio::test]
async fn a_blank_replacement_keeps_the_original_conversation_through_close_and_resume() {
    use ProviderKind::{Antigravity, Claude, Codex};
    use vapor_proto::{
        AdoptSessionRequest, AttachTaskRequest, HandoffReceipt, SessionId, SwapEpoch,
    };
    for (attach, target) in [false, true]
        .into_iter()
        .flat_map(|attach| [Claude, Codex, Antigravity].map(|target| (attach, target)))
    {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut request = AdoptSessionRequest {
            session_id: SessionId("wrapper".into()),
            pid: 0,
            host_id: None,
            provider: ProviderKind::Claude,
            account_id: AccountId("claude:a".into()),
            cwd: "/".into(),
            rex_block: None,
            rex_session: None,
            native_session_id: Some(CONVERSATION.into()),
        };
        let original = state.adopt_session(request.clone()).await.unwrap();
        let id = &original.id;
        request.account_id = AccountId(format!("{}:b", target.as_str()));
        request.provider = target;
        request.native_session_id = None;
        let moved = PoolEvent::HandoffCommitted(HandoffReceipt {
            session_id: request.session_id.clone(),
            swap_epoch: SwapEpoch(1),
            from_account: original.account_id.unwrap(),
            to_account: request.account_id.clone(),
            to_provider: request.provider,
            committed_at_secs: 100,
            reason: None,
        });
        let register = || async {
            if attach {
                let req = AttachTaskRequest {
                    session_id: request.session_id.clone(),
                    pid: 0,
                    host_id: None,
                    account_id: request.account_id.clone(),
                    native_session_id: None,
                    rex_block: None,
                };
                state.attach_task(id, req).await.unwrap().unwrap()
            } else {
                state.adopt_session(request.clone()).await.unwrap()
            }
        };
        if attach {
            register().await;
        }
        state.hold_tasks().apply_pool_event(&moved, 100).unwrap();
        let active = register().await;
        assert_eq!(active.provider, target);
        assert_eq!(active.account_id.as_ref(), Some(&request.account_id));
        let closed = if attach {
            state.hold_tasks().session_ended(id, 0, 102).unwrap()
        } else {
            state
                .hold_tasks()
                .session_lost(&request.session_id, 102)
                .unwrap()
        };
        assert!(!crate::tasks::leaves_nothing(&closed));
        let _rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        assert_eq!(
            resume(&state, id).await.unwrap().as_deref(),
            Some(id.as_str())
        );
        let task = state.get_task(id).unwrap();
        assert_eq!(task.provider, ProviderKind::Claude);
        assert_eq!(task.account_id, Some(AccountId("claude:a".into())));
        let resume = &task.facets[RESUME_FACET];
        assert_eq!(resume["id"], CONVERSATION);
        assert_eq!(resume["account_id"], "claude:a");
        assert!(resume.get("prompt").is_none());
    }
}

// [sessions.reopen] [sessions.options] The replacement can show its welcome
// screen until the person closes it, without ever saving its own conversation.
#[tokio::test]
async fn reopening_an_unconfirmed_handoff_uses_the_client_that_saved_the_conversation() {
    use ProviderKind::{Antigravity, Claude, Codex};
    for (saved, choice, replacement, model) in [
        (Claude, Family::Opus, Codex, "gpt-6.3-astra"),
        (Codex, Family::Astra, Claude, "opus"),
        (Antigravity, Family::Neon, Codex, "gpt-6.3-astra"),
        (Codex, Family::Astra, Codex, "gpt-6.3-astra"),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.state = TaskState::Exited;
        task.provider = replacement;
        task.account_id = Some(AccountId(format!("{}:b", replacement.as_str())));
        let login = format!("{}:a", saved.as_str());
        let native = json!({"provider":saved, "id":CONVERSATION, "account_id":login});
        task.facets.insert(NATIVE_SESSION_FACET.into(), native);
        let chosen = Started::new(choice, Some(Effort::Max));
        task.facets.insert(Started::FACET.into(), chosen.kept_up());
        task.facets.insert(
            OPTIONS.into(),
            json!(Options {
                model: Some(model.into()),
                effort: Some("max".into()),
                permissions: "off".into(),
                ..Options::default()
            }),
        );
        state.hold_tasks().upsert(task);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;

        assert_eq!(resume(&state, "one").await.unwrap().as_deref(), Some("one"));
        let task = state.get_task("one").unwrap();
        let asked = rex.lock().unwrap().clone();
        let [pane] = opens(&asked)[..] else {
            panic!("{asked:?}")
        };
        let command = pane["command"].as_array().unwrap();
        let program = if saved == Antigravity {
            "agy"
        } else {
            saved.as_str()
        };
        assert!(
            command.ends_with(&[json!(program), json!("--task"), json!("one")]),
            "{command:?}"
        );
        assert_eq!(task.provider, saved);
        assert_eq!(task.account_id, Some(AccountId(login.clone())));
        assert_eq!(Started::of(&task), Some(chosen));
        let resume = &task.facets[RESUME_FACET];
        assert_eq!(resume["id"], CONVERSATION);
        assert_eq!(resume["account_id"], login);
        assert!(resume.get("prompt").is_none());
        assert_eq!(
            resume["options"]["model"],
            json!((saved == replacement).then_some(model))
        );
        assert_eq!(resume["options"]["effort"], "max");
        assert_eq!(resume["options"]["permissions"], "off");
    }
}

#[tokio::test]
async fn a_closed_session_comes_back_with_its_conversation() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    state.hold_tasks().upsert(task);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let go = || Some("Go on.".to_owned());
    for _ in 0..2 {
        let id = reopen(&state, "one", "key-2", go()).await.unwrap();
        assert_eq!(id, "one");
    }
    let task = state.get_task("one").unwrap();
    assert_eq!(ended(&task), None);
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!((task.pid, task.session_id), (None, None));
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    // The login that has the conversation, and not the one that ran last.
    let resume = json!({"id": "conversation", "account_id": "codex:a", "prompt": "Go on."});
    assert_eq!(task.facets[RESUME_FACET], resume);
    // With no evidence of earlier limits the wrapper reads the person's settings.
    assert!(!task.facets.contains_key(OPTIONS));

    let asked = rex.lock().unwrap().clone();
    let [pane] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(pane["key"], "key-2");
    // Its client had ended, so the new one takes the place of the old pane.
    assert_eq!(pane["instead"], json!({"group": "s-1", "block": "b-2"}));
    assert!(
        pane["command"]
            .to_string()
            .contains("\"codex\",\"--task\",\"one\"")
    );

    // After the same request ran and ended, it opens nothing again.
    let mut task = state.get_task("one").unwrap();
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task);
    reopen(&state, "one", "key-2", go()).await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

// [sessions.reopen]
#[tokio::test]
async fn an_opencode_session_started_by_hand_opens_again_in_opencode() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.state = TaskState::Exited;
    task.provider = ProviderKind::Claude;
    task.account_id = Some(AccountId("opencode".into()));
    state.hold_tasks().upsert(task);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    reopen(&state, "one", "again", None).await.unwrap();
    let asked = rex.lock().unwrap().clone();
    let command = opens(&asked)[0]["command"].to_string();
    assert!(
        command.contains("\"opencode\",\"--task\",\"one\""),
        "{command}"
    );
}

// [sessions.options]
#[tokio::test]
async fn an_older_session_uses_current_settings_unless_the_person_turned_approvals_off() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task.clone());
    let preview = || super::super::sessions::search(&state, "").0[0].uses_current_settings;
    assert!(preview());
    let subject = vapor_proto::session_approval::Subject {
        host_id: state.host_id().0.clone(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: task.session_id.unwrap().0,
    };
    let db = state.vapor_store().unwrap();
    db.change_session_approval(&subject, 1, false)
        .unwrap()
        .unwrap();
    assert!(!preview());
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    reopen(&state, "one", "again", None).await.unwrap();
    let task = state.get_task("one").unwrap();
    let options = &task.facets[RESUME_FACET]["options"];
    assert_eq!(options["permissions"], "off");
    assert_eq!(options["retries"], true);
    assert_eq!(options["primer"], true);
}

// [sessions.reopen]
#[tokio::test]
async fn a_persistent_draft_keeps_its_mode_even_after_a_change_of_default() {
    let fake = FakeRex::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pool.json");
    let state = fake.give(DaemonState::new(Default::default(), Some(path), None));
    let state = with_logins(state).await;
    let new = |ultra| NewSession {
        family: Family::Astra,
        effort: None,
        ultra,
        ..session("one", "Check the build")
    };
    let mut task = record(&state, "one".into(), new(false)).unwrap();
    let requested = Started::of(&task).unwrap();
    assert_eq!(requested.word(), Some(Effort::Persistent));
    let other = record(&state, "two".into(), new(true)).unwrap();
    let explicit = Started::of(&other).unwrap();
    assert_eq!(explicit.word(), Some(Effort::Ultra));
    assert!(!explicit.persistent);
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task);
    let changed = Choice {
        openrouter_model: None,
        target: Target::Model(Family::Astra),
        effort: Some(Effort::Low),
        ultra: false,
        folder: None,
        login: None,
    };
    models::set_default(&state, changed).await.unwrap();
    assert_eq!(models::usual(&state, Family::Astra), Some(Effort::Low));
    let HomeReply::Draft { choice, .. } = open(&state, "one".into(), None).await.unwrap() else {
        panic!("expected the original draft")
    };
    assert_eq!(choice.effort, Some(Effort::Persistent));
    assert!(!choice.ultra);
}

// [sessions.reopen]
#[tokio::test]
async fn reopening_a_paid_draft_keeps_its_model_after_the_shortcut_changes() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut start = session("one", "Check the build");
    start.family = Family::Kimi;
    start.effort = None;
    let mut task = record(&state, "one".into(), start).unwrap();
    task.state = TaskState::Exited;
    let id = "moonshotai/kimi-k3";
    task.facets.get_mut(Started::FACET).unwrap()["release"] = json!(id);
    state.hold_tasks().upsert(task.clone());
    let HomeReply::Draft { choice, .. } = open(&state, "one".into(), None).await.unwrap() else {
        panic!("expected a draft")
    };
    assert_eq!(choice.target, Target::Model(Family::OpenRouter));
    assert_eq!(choice.openrouter_model.unwrap().as_str(), id);
    assert_eq!(state.get_task("one"), Some(task));
}

// [sessions.reopen]
#[tokio::test]
async fn opening_a_closed_session_without_a_conversation_only_returns_a_draft() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = record(&state, "one".into(), session("one", "Check the build")).unwrap();
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task.clone());
    let reply = open(&state, "one".into(), None).await.unwrap();
    assert_eq!(
        reply,
        HomeReply::Draft {
            prompt: task.prompt.clone(),
            choice: Choice {
                openrouter_model: None,
                target: vapor_proto::home::Target::Model(Family::Fable),
                effort: Some(Effort::High),
                ultra: false,
                folder: Some("/".into()),
                login: None,
            },
        }
    );
    let no = reopen_inner(&state, "one", "later", None, true)
        .await
        .unwrap_err();
    assert!(no.1.contains("session changed"));
    assert_eq!(state.get_task("one"), Some(task));
}

#[tokio::test]
async fn a_client_without_its_conversation_begins_with_the_new_words() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    for (key, words, prompt) in [
        ("key-2", None, "Fix the build"),
        ("key-3", Some("Write the docs"), "Write the docs"),
    ] {
        let mut task = working(&state);
        task.state = TaskState::Exited;
        task.facets.remove(NATIVE_SESSION_FACET);
        state.hold_tasks().upsert(task);
        let words = words.map(str::to_owned);
        reopen(&state, "one", key, words).await.unwrap();
        let task = state.get_task("one").unwrap();
        assert_eq!(task.state, TaskState::Launching);
        assert_eq!(task.prompt, prompt);
        assert_eq!(task.facets.get(RESUME_FACET), None);
    }
}

#[tokio::test]
async fn a_session_whose_program_still_runs_isnt_opened_twice() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.facets.insert(ENDED.into(), json!(Ended::Closed));
    state.hold_tasks().upsert(task);
    let rex = fake.serve(json!([groups()[1]]), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "one", 1234));
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    let no = reopen(&state, "one", "key-2", None).await.unwrap_err();
    assert!(no.1.starts_with("This session is still closing."), "{no:?}");
    assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
    assert!(rex.lock().unwrap().is_empty());
}

/// What a program returns that ended on a hangup.
#[cfg(unix)]
const HANGUP: Option<i32> = Some(1);

/// Starts a program that registers as the wrapper of this session. The thread waits for its
/// end, and returns the signal that ended it.
#[cfg(unix)]
async fn wrapper(
    state: &DaemonState,
    task: &TaskRecord,
) -> (u32, std::thread::JoinHandle<Option<i32>>) {
    use std::os::unix::process::ExitStatusExt;
    let mut program = std::process::Command::new("sleep");
    let mut program = vapor_os::process::own_group(program.arg("60"))
        .spawn()
        .unwrap();
    let (pid, id) = (program.id(), task.session_id.clone().unwrap());
    let host = Some(state.host_id());
    state.register_wrapper(&id, host, pid).await.unwrap();
    let end = std::thread::spawn(move || program.wait().unwrap().signal());
    (pid, end)
}

#[cfg(unix)]
fn runs_still(pid: u32) -> bool {
    vapor_os::process::is_alive(pid) != Some(false)
}

#[cfg(unix)]
#[tokio::test]
async fn a_closed_session_comes_back_while_rex_still_keeps_its_program() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    let (pid, end) = wrapper(&state, &task).await;
    let rex = fake.serve(json!([groups()[1]]), move |ask| {
        assert!(
            ask["run"] != "open" || !runs_still(pid),
            "two clients at once"
        );
        willing(ask)
    });
    until(&state, Rex::Connected).await;
    // Nobody closed it, so nothing happens to it.
    reopen(&state, "one", "key-2", None).await.unwrap();
    assert!(runs_still(pid));

    task.facets.insert(ENDED.into(), json!(Ended::Closed));
    state.hold_tasks().upsert(task);
    reopen(&state, "one", "key-2", None).await.unwrap();
    assert_eq!(end.join().unwrap(), HANGUP);
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

// [missions.recover] [sessions.rex-untouched]
#[tokio::test]
async fn sweep_panes_remembers_a_mission_pane_when_a_retry_replaces_its_only_record() {
    use crate::rex_link::tests::list;
    for (role, interrupted) in [
        (Role::Chat, false),
        (Role::Worker, false),
        (Role::Worker, true),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        let session = vapor_proto::SessionId("vapor-1234-1".into());
        task.session_id = Some(session.clone());
        if !interrupted {
            task.state = TaskState::Failed;
        }
        task.facets.insert(OPENING.into(), "one".into());
        task.facets
            .insert(missions::FACET.into(), missions::facet_in("m", role, None));
        state.hold_tasks().upsert(task);
        if interrupted {
            // The manager can retry before the lost-session check clears this mark.
            let task = state.hold_tasks().session_lost(&session, 2).unwrap();
            assert!(lost::marked(&task));
        }
        let rex = fake.serve(groups(), |ask| {
            // The old block survived a failed replacement split.
            if ask["run"] == "look" {
                return Some(json!({"done": {"ended": true}}));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        if interrupted {
            state.sweep_panes(DaemonState::now_secs()).await;
            assert!(
                list(&rex).is_empty(),
                "leave recovery in control until the retry"
            );
        }
        reopen(&state, "one", "another", None).await.unwrap();
        let reopened = state.get_task("one").unwrap();
        assert_eq!(reopened.rex_block.as_deref(), Some("b-new"));
        assert_eq!(opens(&list(&rex))[0]["instead"]["block"], "b-2");

        // The old task was the only record naming that block. A restart after
        // the retry must leave the original block eligible for an exit check.
        let later = fake.after_restart();
        let state = later.daemon();
        let rex = later.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        state
            .sweep_panes(DaemonState::now_secs() + rex_link::KEEP_ERROR_SECS)
            .await;
        let asked = list(&rex);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0]["run"], "close");
        assert_eq!(asked[0]["block"], "b-2");
        assert_eq!(asked[0]["group"], "s-1");
        assert_eq!(asked[0]["ended_only"], true);
    }
}

#[tokio::test]
async fn a_session_that_the_person_started_isnt_opened_twice() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    // Its client says goodbye, and its wrapper stays. It never claimed a start.
    task.state = TaskState::Exited;
    let (pid, wrapper) = (std::process::id(), task.session_id.clone().unwrap());
    let host = Some(state.host_id());
    state.register_wrapper(&wrapper, host, pid).await.unwrap();
    state.hold_tasks().upsert(task);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    let no = reopen(&state, "one", "key-2", None).await.unwrap_err();
    assert!(no.1.starts_with("This session is still closing."), "{no:?}");
    assert_eq!(state.get_task("one").unwrap().session_id, Some(wrapper));
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_session_that_just_closed_waits_for_its_program_to_end() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let mut task = working(&state);
    let since = Instant::now();
    // A session that runs keeps nobody waiting.
    assert_eq!(leaves(&state, "one").await, None);
    task.facets.insert(ENDED.into(), json!(Ended::Closed));
    state.hold_tasks().upsert(task);
    assert_eq!(leaves(&state, "one").await.as_deref(), Some("b-2"));
    assert_eq!(since.elapsed(), Duration::ZERO);

    let file = home.path().join(".local/state/vapor/starts/one");
    let wrapper = fs::File::open(file).unwrap();
    wrapper.lock().unwrap();
    let ends = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        wrapper.unlock().unwrap();
    };
    tokio::join!(leaves(&state, "one"), ends);
    let waited = since.elapsed();
    assert!(
        waited < CLOSING && waited >= Duration::from_secs(3),
        "{waited:?}"
    );
}

#[tokio::test]
async fn a_session_asks_only_an_unused_shell_to_leave_its_pane() {
    for (ours, folder, asks) in [
        (true, "/", true),
        (true, "/tmp", false),
        (false, "/", false),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.state = TaskState::Failed;
        task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
        if ours {
            task.facets.insert(ONE_CLIENT.into(), true.into());
        }
        state.hold_tasks().upsert(task);
        let rex = fake.serve(groups(), move |ask| {
            let shell = json!({"shell": u32::MAX, "folder": folder, "text": "$ ", "ready": true});
            if ask["run"] == "look" {
                return Some(json!({ "done": shell }));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        reopen(&state, "one", "key-2", None).await.unwrap();
        let asked = rex.lock().unwrap().clone();
        // Rex puts the new pane there only if the shell has left.
        let old = json!({"group": "s-1", "block": "b-2"});
        assert_eq!(opens(&asked)[0]["instead"], old);
        let leaves = asked.iter().filter(|ask| ask["run"] == "leave");
        assert_eq!(leaves.count(), usize::from(asks), "{ours}, {folder}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_that_rex_brought_back_in_a_shell_closes_before_its_shell() {
    for (used, expected) in [
        (
            false,
            &["close", "look", "look", "leave", "look", "close"][..],
        ),
        (true, &["close", "look", "look", "close"]),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.facets.insert(OPENING.into(), "one".into());
        let (pid, end) = wrapper(&state, &task).await;
        state.hold_tasks().upsert(task);
        let mut shell = true;
        let rex = fake.serve(groups(), move |ask| {
            let text = if used { "$ ls\nsrc\n$ " } else { "$ " };
            let done = match ask["run"].as_str().unwrap() {
                "close" if shell => json!({"stays": true}),
                "look" if shell => {
                    assert!(!runs_still(pid), "the shell waits for the session");
                    json!({"shell": u32::MAX, "folder": "/", "text": text, "ready": true})
                }
                "look" => json!({"ended": true}),
                "leave" => {
                    shell = false;
                    json!({})
                }
                _ => json!({}),
            };
            Some(json!({ "done": done }))
        });
        until(&state, Rex::Connected).await;
        close(&state, "one").await.unwrap();
        assert_eq!(end.join().unwrap(), HANGUP);
        assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
        let asked = rex.lock().unwrap().clone();
        let runs = asked.iter().map(|ask| ask["run"].as_str().unwrap());
        assert_eq!(runs.collect::<Vec<_>>(), expected);
    }
}

#[tokio::test]
async fn the_pane_of_a_client_that_never_started_isnt_lost() {
    let mut task = working(&DaemonState::new(Default::default(), None, None));
    assert_eq!(lost_pane(&task), None, "it works");
    task.state = TaskState::Failed;
    assert_eq!(lost_pane(&task), None, "it crashed");
    // A failed resume keeps this mark too.
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    assert_eq!(lost_pane(&task), Some("b-2"));
    task.session_id = None;
    assert_eq!(lost_pane(&task), None);
}

#[tokio::test]
async fn clearing_closes_the_pane_of_a_session_that_ended_by_itself() {
    let shell = |text: &str| json!({"shell": u32::MAX, "folder": "/", "text": text, "ready": true});
    let unused = &["look", "look", "leave", "look", "close"][..];
    for (now, lost, inside, expected) in [
        (
            TaskState::Exited,
            false,
            json!({"ended": true}),
            &["look", "close"][..],
        ),
        (TaskState::Failed, true, shell("$ "), unused),
        // Rex doesn't close a shell, and nobody asks one to end that was used.
        (
            TaskState::Failed,
            true,
            shell("$ ls\nsrc\n$ "),
            &["look", "look", "close"],
        ),
        (TaskState::Working, false, json!({"vapor": true}), &[]),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.state = now;
        task.facets.insert(OPENING.into(), "one".into());
        if lost {
            task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
        }
        state.hold_tasks().upsert(task);
        let mut left = false;
        let rex = fake.serve(groups(), move |ask| {
            let run = ask["run"].as_str().unwrap();
            left |= run == "leave";
            let done = match run {
                "look" if left => json!({"ended": true}),
                "look" => inside.clone(),
                _ => json!({}),
            };
            Some(json!({ "done": done }))
        });
        until(&state, Rex::Connected).await;
        clear(&state, "one").await;
        let asked = rex.lock().unwrap().clone();
        let runs = asked.iter().map(|ask| ask["run"].as_str().unwrap());
        assert_eq!(runs.collect::<Vec<_>>(), expected);
    }
}

#[tokio::test]
async fn clearing_never_ends_a_client_that_only_lost_touch_with_vapor() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    state.hold_tasks().upsert(task);
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "one", 1), "it runs");
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    clear(&state, "one").await;
    tokio::time::resume();
    // Rex answers in order, so it would have heard of the other pane first.
    rex_link::close(&state, "b-1").await.unwrap();
    let asked = rex.lock().unwrap().clone();
    let blocks: Vec<_> = asked.iter().map(|ask| &ask["block"]).collect();
    assert_eq!(blocks, ["b-1"]);
}

#[tokio::test]
async fn closing_a_session_is_final() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    working(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    close(&state, "one").await.unwrap();
    assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
    let asked = rex.lock().unwrap().clone();
    let first = &asked[0];
    assert_eq!(
        (&first["run"], &first["block"]),
        (&json!("close"), &json!("b-2"))
    );
    // The person's own groups stay, also when they are empty.
    assert_eq!(first["tidy"], false);
    let home = state.effective_home_dir();
    assert!(
        !mission_receipts::claim(&home, "one", 1),
        "a late pane started a client"
    );
}

#[tokio::test]
async fn an_uncertain_start_is_settled_before_the_next_one() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), |ask| {
        (ask["run"] == "group").then(|| willing(ask).unwrap())
    });
    until(&state, Rex::Connected).await;
    assert_eq!(settle(&state, "key").await, Settled::Never);
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    assert_eq!(state.get_task("key").unwrap().rex_block, None);
    let home = state.effective_home_dir();
    assert_eq!(settle(&state, "key").await, Settled::Never);
    assert!(
        !mission_receipts::claim(&home, "key", 1),
        "it started after a no"
    );
    assert!(ended(&state.get_task("key").unwrap()).is_some());

    // Rex may have opened a pane for the lost request, and its wrapper has given up. The same
    // key in Rex would bring that pane back.
    until(&state, Rex::Connecting).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    let asked = rex.lock().unwrap().clone();
    let opening = opens(&asked)[0]["key"].as_str().unwrap();
    assert_ne!(opening, "key");
    let task = state.get_task("key").unwrap();
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    // The pane of the first request comes before the second one, and may not take its place.
    let command = opens(&asked)[0]["command"].to_string();
    assert!(command.contains(&format!("\"VAPOR_OPENING={opening}\"")));
    let claim = |opening| mission_receipts::try_claim(&home, "key", opening, 1).unwrap();
    assert!(!claim("key"));
    assert!(claim(opening));
}

// [prompt.start] [sessions.reopen]
#[tokio::test]
async fn retrying_an_unconfirmed_start_checks_the_new_policy_before_opening_a_pane() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let task = record(&state, "pending".into(), session("pending", "Review")).unwrap();
    state.hold_tasks().upsert(task.clone());
    state.connections_only_for_test(true);
    let refused = launch(&state, &task, None, "vapor".into()).await;
    assert!(matches!(refused, Err(No(Refusal::Changed, _))));
    assert!(opens(&rex.lock().unwrap()).is_empty());
    let after = state.get_task(&task.id).unwrap();
    assert_eq!(after.state, TaskState::Failed);
    assert_eq!(after.prompt, task.prompt);
}

#[tokio::test]
async fn a_start_that_rex_never_answered_goes_on_with_the_next_connection() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), |ask| {
        (ask["run"] == "group").then(|| willing(ask).unwrap())
    });
    until(&state, Rex::Connected).await;
    let new = |key: &str| session(key, "Fix the build");
    begin(&state, new("one")).await.unwrap();
    assert_eq!(state.get_task("one").unwrap().rex_block, None);
    // Rex has forgotten the key of this one.
    let mut old = record(&state, "old".into(), new("old")).unwrap();
    old.updated_at_secs = 1;
    state.hold_tasks().upsert(old);

    until(&state, Rex::Connecting).await;
    let mut events = state.subscribe();
    let checked = watch_version(&state);
    let turn = state.session_turn().lock().await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    checked.await;
    assert!(opens(&rex.lock().unwrap()).is_empty());
    drop(turn);
    let task = |id: &str| state.get_task(id).unwrap();
    while task("one").rex_block.is_none() || ended(&task("old")).is_none() {
        events.recv().await.unwrap();
    }
    let asked = rex.lock().unwrap().clone();
    let [open] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(open["key"], "one");
    let home = state.effective_home_dir();
    assert!(!mission_receipts::claim(&home, "old", 1), "it starts late");
}

#[tokio::test]
async fn sweep_panes_settles_a_start_whose_wrapper_outlived_the_timeout() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    let mut row = record(&state, "slow".into(), session("slow", "Fix the build")).unwrap();
    row.rex_session = "s-1".into();
    row.rex_block = Some("b-2".into());
    let at = row.updated_at_secs + STARTING.as_secs() + 1;
    state.hold_tasks().upsert(row);
    let running = mission_receipts::hold(&home, "slow", "slow", 1)
        .unwrap()
        .unwrap();
    settle_timeout(&state, "slow", None).await;
    state.sweep_panes(at).await;
    assert!(starting(&state.get_task("slow").unwrap()));
    // A concurrent fork can briefly hold a copy of this descriptor.
    running.unlock().unwrap();
    // The wrapper died without ever registering. No PID went to the normal reaper.
    state.sweep_panes(at + 30).await;
    assert_eq!(state.get_task("slow").unwrap().state, TaskState::Failed);
    assert!(rex.lock().unwrap().is_empty(), "leave the error readable");
}

#[tokio::test]
async fn a_timeout_waiting_for_the_lock_cannot_stop_a_new_opening() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = record(&state, "key".into(), session("key", "Fix the build")).unwrap();
    state.hold_tasks().upsert(task.clone());
    let turn = state.session_turn().lock().await;
    let opening = task.facets.get(OPENING).cloned();
    let timer = settle_timeout(&state, "key", opening.as_ref());
    tokio::pin!(timer);
    tokio::select! {
        biased;
        () = &mut timer => panic!("the timer skipped the lock"),
        () = std::future::ready(()) => {}
    }
    let home = state.effective_home_dir();
    assert!(mission_receipts::allow(&home, "key", "next").unwrap());
    task.facets.insert(OPENING.into(), json!("next"));
    state.hold_tasks().upsert(task.clone());
    drop(turn);
    timer.await;
    assert_eq!(state.get_task("key"), Some(task));
    assert!(mission_receipts::try_claim(&home, "key", "next", 1).unwrap());
}

#[tokio::test]
async fn a_start_ran_when_its_client_registered_or_its_wrapper_runs() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "runs", 1));
    fs::write(home.join(".local/state/vapor/starts/gone"), "1").unwrap();
    for (id, registered, ran) in [
        ("registered", true, true),
        ("runs", false, true),
        ("gone", false, false),
        ("late", false, false),
    ] {
        let mut task = record(&state, id.into(), session(id, "Fix the build")).unwrap();
        task.rex_block = Some("b-2".into());
        task.session_id = registered.then(|| vapor_proto::SessionId(id.into()));
        state.hold_tasks().upsert(task);
        let settled = settle(&state, id).await;
        assert_eq!(settled == Settled::Started(id.into()), ran, "{id}");
        let task = state.get_task(id).unwrap();
        assert_eq!(ended(&task).is_none(), ran, "{id}");
    }
    assert!(!mission_receipts::claim(&home, "late", 1), "it starts late");
}

#[tokio::test]
async fn a_start_that_nobody_registers_fails_by_itself() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut events = state.subscribe();
    // The manager of a mission looks after its workers, and not after its first chat.
    let chat = Some(("mission-1".to_owned(), Role::Chat));
    for (key, mission) in [("key", None), ("mission-1-chat", chat)] {
        let new = || NewSession {
            mission: mission.clone(),
            ..session(key, "Fix the build")
        };
        begin(&state, new()).await.unwrap();
        // Nothing waits for real when the clock stands still.
        tokio::time::pause();
        while ended(&state.get_task(key).unwrap()).is_none() {
            events.recv().await.unwrap();
        }
        tokio::time::resume();
        let task = state.get_task(key).unwrap();
        assert_eq!(task.headline, "It never started.");
        // The same request can try again.
        begin(&state, new()).await.unwrap();
        assert_eq!(ended(&state.get_task(key).unwrap()), None);
    }
}

// [missions.recover] A later attempt can time out after a worker made progress.
#[tokio::test]
async fn a_reopen_timeout_distinguishes_the_saved_conversation_from_the_new_attempt() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let new = NewSession {
        mission: Some(("m-1".into(), Role::Worker)),
        ..session("m-1-w1", "Check the build.")
    };
    let mut task = record(&state, "m-1-w1".into(), new).unwrap();
    task.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({"id": "first", "account_id": "claude:a"}),
    );
    let first = task.facets.get(OPENING).cloned();
    open_again(&mut task, "m-1-w1-2", Some("Check the tests.".into()));
    task.rex_block = Some("b-2".into());
    let deadline = task.updated_at_secs + STARTING.as_secs();
    state.hold_tasks().upsert(task);

    settle_timeout(&state, "m-1-w1", first.as_ref()).await;
    let task = || state.get_task("m-1-w1").unwrap();
    assert!(starting(&task()));
    reap_starts(&state, deadline - 1).await;
    assert!(starting(&task()));
    reap_starts(&state, deadline).await;
    let failed = task();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(
        failed.headline,
        "The client timed out while reopening the conversation."
    );
    assert_eq!(super::conversation(&failed), Some(("first", "claude:a")));
    assert_eq!(failed.facets[RESUME_FACET]["prompt"], "Check the tests.");
}

#[tokio::test]
async fn a_wrapper_that_exits_after_claiming_its_start_receipt_still_settles() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    let mut task = record(
        &state,
        "claim-crash".into(),
        session("claim-crash", "Fix the build"),
    )
    .unwrap();
    task.rex_block = Some("b-2".into());
    let overdue_at = task.updated_at_secs + STARTING.as_secs();
    let opening = task.facets.get(OPENING).cloned();
    state.hold_tasks().upsert(task);

    // The wrapper claims its start receipt lock, then stalls past STARTING.
    let receipt = mission_receipts::hold(&home, "claim-crash", "claim-crash", std::process::id())
        .unwrap()
        .expect("claim start receipt");

    settle_timeout(&state, "claim-crash", opening.as_ref()).await;
    assert_eq!(ended(&state.get_task("claim-crash").unwrap()), None);

    // The wrapper now crashes before calling attach; the periodic start sweep settles it.
    // Unlock explicitly because a concurrent test fork can briefly inherit the open fd.
    receipt.unlock().unwrap();
    drop(receipt);
    reap_starts(&state, overdue_at).await;

    let task = state.get_task("claim-crash").unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.headline, NEVER_STARTED);
}

#[test]
fn the_list_knows_why_a_session_ended() {
    let state = DaemonState::new(Default::default(), None, None);
    let mut task = working(&state);
    assert_eq!(ended(&task), None);
    task.state = TaskState::Exited;
    assert_eq!(ended(&task), Some(Ended::Exited));
    task.headline = crate::tasks::CLOSED_IN_REX.into();
    assert_eq!(ended(&task), Some(Ended::Closed));
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({}));
    assert_eq!(ended(&task), Some(Ended::Lost));
    task.facets.insert(ENDED.into(), json!("group_closed"));
    assert_eq!(ended(&task), Some(Ended::GroupClosed));
}

#[tokio::test]
async fn a_conversation_never_runs_in_two_sessions() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let running = working(&state);
    let mut old = running.clone();
    old.id = "old".into();
    old.state = TaskState::Exited;
    old.updated_at_secs = 9;
    let mut far = old.clone();
    far.id = "far".into();
    far.host_id = Some(HostId("elsewhere".into()));
    for task in [old, far] {
        state.hold_tasks().upsert(task);
    }
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let one = || Ok("one".to_owned());
    assert_eq!(reopen(&state, "old", "key-2", None).await, one());
    for id in ["one", "old", "conversation"] {
        assert_eq!(resume(&state, id).await, one().map(Some), "{id}");
    }
    assert_eq!(resume(&state, "far").await, Ok(None));
    open(&state, "old".into(), Some("b-1".into()))
        .await
        .unwrap();
    let asked = rex.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        (&asked[0]["run"], &asked[0]["block"]),
        (&json!("focus"), &json!("b-2"))
    );
}

const CONVERSATION: &str = "0f8e6c1a-1111-4222-8333-444455556666";

/// Writes a Claude conversation that ran without Vapor. Returns its folder, and the place
/// where the login `claude:a` looks for it.
fn conversation(state: &DaemonState) -> (String, PathBuf) {
    let home = state.effective_home_dir();
    let folder = home.join("api");
    fs::create_dir(&folder).unwrap();
    let folder = folder.to_string_lossy().into_owned();
    let file = conversation_path(&home.join(".claude"), &folder, CONVERSATION);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let line = json!({"type": "user", "cwd": folder, "sessionId": CONVERSATION});
    fs::write(file, format!("{line}\n")).unwrap();
    let login = home.join("logins/claude");
    let copy = conversation_path(&login, &folder, CONVERSATION);
    (folder, copy)
}

#[tokio::test]
async fn a_conversation_from_outside_becomes_one_session() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let (folder, copy) = conversation(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let nobody = "0f8e6c1a-9999-4222-8333-444455556666";
    assert_eq!(resume(&state, nobody).await, Ok(None));
    let (one, two) = tokio::join!(resume(&state, CONVERSATION), resume(&state, CONVERSATION));
    let id = one.unwrap().unwrap();
    assert_eq!(two.unwrap(), Some(id.clone()));

    let task = state.get_task(&id).unwrap();
    assert_eq!(task.cwd, folder);
    assert_eq!(task.title, "Resume Claude conversation 0f8e6c1a");
    let resumed = json!({"id": CONVERSATION, "account_id": "claude:a"});
    assert_eq!(task.facets[RESUME_FACET], resumed);
    assert!(runs_conversation(&task, CONVERSATION));
    assert!(copy.is_file());
    let asked = rex.lock().unwrap().clone();
    let [pane] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(pane["folder"], *folder);
}

/// A file of a conversation: the login that has it, its ID and its owner, the conversation that
/// it was copied from, how many messages were copied, and the hour of each message.
type Written<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, usize, &'a [u8]);

/// Writes it the way Claude Code does, with the time of its last message.
fn written(state: &DaemonState, file: Written<'_>) {
    let (login, id, owner, from, copied, hours) = file;
    let home = state.effective_home_dir();
    let folder = home.join("api");
    fs::create_dir_all(&folder).unwrap();
    let own = json!({
        "type": "session-owner", "via": "login", "accountUuid": owner, "sessionId": id,
    });
    let mut rows = vec![own.to_string()];
    for (n, hour) in hours.iter().enumerate() {
        let at = format!("2026-12-23T{hour:02}:00:00.000Z");
        let answers = from.is_some() && n >= copied;
        let kind = if answers { "assistant" } else { "user" };
        let from = from.filter(|_| n < copied);
        let from = from.map(|id| json!({"sessionId": id, "messageUuid": at}));
        let row = json!({
            "type": kind, "uuid": at, "timestamp": at, "cwd": folder, "forkedFrom": from,
        });
        rows.push(row.to_string());
    }
    let name = if login == "a" { "claude" } else { login };
    let profile = home.join("logins").join(name);
    let path = conversation_path(&profile, &folder.to_string_lossy(), id);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, rows.join("\n")).unwrap();
    let last = 1_797_984_000 + u64::from(*hours.last().unwrap()) * 3600;
    let last = std::time::UNIX_EPOCH + std::time::Duration::from_secs(last);
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(last).unwrap();
    let account = json!({"oauthAccount": {"accountUuid": login}});
    fs::write(profile.join(".claude.json"), account.to_string()).unwrap();
}

/// Adds a session with conversation `id`, as its record says.
fn recorded(state: &DaemonState, name: &str, id: &str, login: &str, now: TaskState) {
    let mut task = working(state);
    (task.id, task.provider) = (name.into(), ProviderKind::Claude);
    task.session_id = Some(vapor_proto::SessionId(format!("wrapper-{name}")));
    task.account_id = Some(AccountId(login.into()));
    let folder = state.effective_home_dir().join("api");
    task.cwd = folder.to_string_lossy().into_owned();
    (task.state, task.rex_block, task.pid) = (now, None, None);
    let native = json!({"provider": "claude", "id": id, "account_id": login});
    task.facets.insert(NATIVE_SESSION_FACET.into(), native);
    let mut tasks = state.hold_tasks();
    tasks.remove("one");
    tasks.upsert(task);
}

async fn second_login(state: &DaemonState) {
    let mut login = state.accounts().await;
    login.retain(|login| login.id.0 == "claude:a");
    let mut login = login.remove(0);
    login.id = AccountId("claude:b".into());
    let folder = state.effective_home_dir().join("logins/b");
    login.config_dir = Some(folder.to_string_lossy().into_owned());
    state.upsert_account(login).await.unwrap();
}

const SECOND: &str = "0f8e6c1a-2222-4222-8333-444455556666";
const THIRD: &str = "0f8e6c1a-3333-4222-8333-444455556666";

/// Claude Code makes a copy with its own ID when another login opens a conversation, and only
/// the copy grows. Vapor 0.7.85 kept the ID from before the copy, so opening the session again
/// lost all that came after its last move.
#[tokio::test]
async fn a_session_that_moved_twice_opens_with_all_that_was_said() {
    for typed in [false, true] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        second_login(&state).await;
        for login in ["a", "b"] {
            written(&state, (login, CONVERSATION, "a", None, 0, &[8]));
            let copy = (login, SECOND, "b", Some(CONVERSATION), 1, &[8, 14][..]);
            written(&state, copy);
        }
        written(&state, ("a", THIRD, "a", Some(SECOND), 2, &[8, 14, 18]));
        recorded(&state, "kept", SECOND, "claude:a", TaskState::Exited);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let opened = match typed {
            true => resume(&state, CONVERSATION).await.unwrap().unwrap(),
            false => reopen(&state, "kept", "again", None).await.unwrap(),
        };
        assert_eq!(opened, "kept");
        let task = state.get_task("kept").unwrap();
        assert_eq!(task.facets[RESUME_FACET]["id"], THIRD, "{typed}");
        assert_eq!(task.facets[RESUME_FACET]["account_id"], "claude:a");
        // Every ID that it ever had leads to the pane that is open now.
        for id in [CONVERSATION, SECOND, THIRD] {
            let shown = resume(&state, id).await.unwrap();
            assert_eq!(shown.as_deref(), Some("kept"), "{id}");
        }
        assert_eq!(opens(&rex.lock().unwrap().clone()).len(), 1);
    }
}

/// Somebody went on from a session's conversation in another session, on the same login or on
/// another one. The first one opens with its own, also while the other one runs.
#[tokio::test]
async fn a_session_leaves_the_branch_of_another_one_alone() {
    for owner in ["a", "b"] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        second_login(&state).await;
        written(&state, ("a", CONVERSATION, "a", None, 0, &[8]));
        let branch = (owner, SECOND, owner, Some(CONVERSATION), 1, &[8, 10][..]);
        written(&state, branch);
        let ended = TaskState::Exited;
        recorded(&state, "kept", CONVERSATION, "claude:a", ended);
        let login = format!("claude:{owner}");
        recorded(&state, "other", SECOND, &login, TaskState::Working);
        let _rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let done = reopen(&state, "kept", "again", None).await;
        assert_eq!(done, Ok("kept".to_owned()), "{owner}");
        let known = &state.get_task("kept").unwrap().facets[NATIVE_SESSION_FACET];
        assert_eq!(known["id"], CONVERSATION, "{owner}");
    }
}

/// A session of 0.7.85 still runs while the daemon is new. It has the copy open, and its record
/// has the first ID, as the record of a closed session on the same login does.
#[tokio::test]
async fn a_closed_session_leaves_what_a_running_one_has_open() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    second_login(&state).await;
    for login in ["a", "b"] {
        written(&state, (login, CONVERSATION, "a", None, 0, &[8]));
    }
    let copy = ("b", SECOND, "b", Some(CONVERSATION), 1, &[8, 10][..]);
    written(&state, copy);
    let ended = TaskState::Exited;
    recorded(&state, "closed", CONVERSATION, "claude:b", ended);
    recorded(&state, "runs", CONVERSATION, "claude:b", TaskState::Working);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let opened = reopen(&state, "closed", "again", None).await;
    assert_eq!(opened, Ok("runs".to_owned()));
    assert!(opens(&rex.lock().unwrap().clone()).is_empty());
}

/// Somebody types the ID of the morning. A session that ended then has it in its record, but the
/// conversation went on in a copy on another login. A new pane opens the copy, unless a session
/// has it open.
#[tokio::test]
async fn an_id_of_the_morning_leads_to_what_was_said_since() {
    for running in [true, false] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        second_login(&state).await;
        for login in ["a", "b"] {
            written(&state, (login, CONVERSATION, "a", None, 0, &[8]));
        }
        let copy = ("b", SECOND, "b", Some(CONVERSATION), 1, &[8, 14][..]);
        written(&state, copy);
        let ended = TaskState::Exited;
        recorded(&state, "morning", CONVERSATION, "claude:a", ended);
        if running {
            recorded(&state, "noon", SECOND, "claude:b", TaskState::Working);
        }
        let _rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let opened = resume(&state, CONVERSATION).await.unwrap().unwrap();
        assert_eq!(opened == "noon", running, "{opened}");
        assert_ne!(opened, "morning");
        let task = state.get_task(&opened).unwrap();
        assert!(runs_conversation(&task, SECOND), "{opened}");
    }
}

/// The person opened one conversation in two sessions. After a restart of Rex each one goes on
/// with its own part, whichever Vapor saved the records. Their common ID leads to both.
#[tokio::test]
async fn two_sessions_from_one_conversation_stay_two() {
    const FIRST: &str = CONVERSATION;
    fn first<'a>(login: &'a str, hours: &'a [u8]) -> Written<'a> {
        (login, FIRST, "a", None, 0, hours)
    }
    let second = |login| -> Written<'static> { (login, SECOND, "b", Some(FIRST), 1, &[8, 10]) };
    let moved: Written = ("a", THIRD, "a", Some(SECOND), 2, &[8, 10, 14]);
    let other: Written = ("c", THIRD, "c", Some(FIRST), 1, &[8, 14]);
    for (case, files, sessions) in [
        (
            "each on its own login",
            vec![first("a", &[8, 9]), first("b", &[8]), second("b")],
            [(FIRST, "a", FIRST), (SECOND, "b", SECOND)],
        ),
        (
            "the second moved to the login of the first, which went on",
            vec![first("a", &[8, 12]), second("a"), moved, second("b")],
            [(FIRST, "a", FIRST), (THIRD, "a", THIRD)],
        ),
        (
            "the second moved to the login of the first, which stood idle",
            vec![first("a", &[8]), second("a"), moved, second("b")],
            [(FIRST, "a", FIRST), (THIRD, "a", THIRD)],
        ),
        (
            "0.7.85 kept the first ID of both",
            vec![
                first("a", &[8]),
                first("b", &[8]),
                second("b"),
                first("c", &[8]),
                other,
            ],
            [(FIRST, "b", SECOND), (FIRST, "c", THIRD)],
        ),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        for name in ["b", "c"] {
            let mut login = state.accounts().await;
            login.retain(|login| login.id.0 == "claude:a");
            let mut login = login.remove(0);
            login.id = AccountId(format!("claude:{name}"));
            let folder = state.effective_home_dir().join("logins").join(name);
            login.config_dir = Some(folder.to_string_lossy().into_owned());
            state.upsert_account(login).await.unwrap();
        }
        for file in files {
            written(&state, file);
        }
        let names = ["first", "second"];
        for (name, (id, login, _)) in names.into_iter().zip(sessions) {
            let login = format!("claude:{login}");
            recorded(&state, name, id, &login, TaskState::Exited);
        }
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let mut opened = Vec::new();
        for name in names {
            let answer = reopen(&state, name, "again", None).await.unwrap();
            let task = state.get_task(name).unwrap();
            let has = task.facets[NATIVE_SESSION_FACET]["id"].clone();
            opened.push((answer, has));
        }
        let expected = names.into_iter().zip(sessions);
        let expected = expected.map(|(name, (_, _, id))| (name.to_owned(), json!(id)));
        assert_eq!(opened, expected.collect::<Vec<_>>(), "{case}");
        if case.starts_with("0.7.85") {
            let ask = resume(&state, FIRST).await.unwrap_err().1;
            for id in [SECOND, THIRD] {
                assert!(
                    ask.contains(&format!("vapor sessions resume {id}")),
                    "{ask}"
                );
                let shown = resume(&state, id).await.unwrap();
                assert!(shown.is_some_and(|name| names.contains(&&*name)), "{id}");
            }
        }
        assert_eq!(opens(&rex.lock().unwrap().clone()).len(), 2, "{case}");
    }
}

/// A move to another client leaves the first conversation behind in the middle of its work. Its
/// ID is the one that somebody has in their notes, days later.
#[tokio::test]
async fn the_first_id_of_a_session_that_went_to_another_client_leads_to_that_session() {
    const NOW: &str = "01a29d9f-6a00-7222-8333-444455556666";
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let (_folder, _copy) = conversation(&state);
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let db = state.vapor_store().unwrap();
    for (client, id) in [
        (ProviderKind::Claude, CONVERSATION),
        (ProviderKind::Codex, NOW),
    ] {
        let login = format!("{}:a", client.as_str());
        let mut task = working(&state);
        task.provider = client;
        let native = json!({"provider": client, "id": id, "account_id": login});
        task.facets.insert(NATIVE_SESSION_FACET.into(), native);
        task.account_id = Some(AccountId(login));
        state.hold_tasks().upsert(task.clone());
        db.upsert_task(&task).unwrap();
        let sid = trail_session_id(client.as_str(), id).unwrap();
        db.remember_chapter_source(&state.host_id().0, &task, "birth", &sid)
            .unwrap();
    }
    assert_eq!(resume(&state, NOW).await, Ok(Some("one".into())));
    assert_eq!(resume(&state, CONVERSATION).await, Ok(Some("one".into())));
}

#[tokio::test]
async fn a_conversation_that_rex_refused_leaves_nothing_behind() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let (_, copy) = conversation(&state);
    let mut tries = 0;
    let _rex = fake.serve(groups(), move |ask| {
        tries += usize::from(ask["run"] == "open");
        match ask["run"].as_str() {
            Some("open") if tries == 1 => Some(json!({"no": "code=bad_request"})),
            Some("open") => None,
            _ => willing(ask),
        }
    });
    until(&state, Rex::Connected).await;
    let no = resume(&state, CONVERSATION).await.unwrap_err();
    assert_eq!(no.0, Refusal::Rex);
    assert!(!copy.exists());
    assert!(state.list_tasks().is_empty());

    // Rex goes away the next time. Its pane may be open, and then it needs the files.
    let id = resume(&state, CONVERSATION).await.unwrap().unwrap();
    let task = state.get_task(&id).unwrap();
    assert_eq!((task.state, task.rex_block), (TaskState::Launching, None));
    assert!(copy.is_file());
}

/// Second look at start-fixes. No client ever ran for this request, so nobody turned anything
/// off in it.
#[tokio::test]
async fn second_look_a_request_that_never_started_comes_back_with_the_usual_help() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut tries = 0;
    let _rex = fake.serve(groups(), move |ask| {
        tries += usize::from(ask["run"] == "open");
        match ask["run"].as_str() {
            Some("open") if tries == 1 => Some(json!({"no": "code=bad_request"})),
            _ => willing(ask),
        }
    });
    until(&state, Rex::Connected).await;
    let first = "0123456789abcdef0123456789abcdef";
    let second = "fedcba9876543210fedcba9876543210";
    let choice = Choice {
        openrouter_model: None,
        target: vapor_proto::home::Target::Model(Family::Fable),
        effort: Some(Effort::High),
        ultra: false,
        folder: Some("/".into()),
        login: None,
    };
    let prompt = "Check the build".to_owned();
    start(&state, first.into(), prompt, choice, None, None, None)
        .await
        .unwrap_err();
    let reply = open(&state, first.into(), None).await.unwrap();
    let HomeReply::Draft { prompt, choice } = reply else {
        panic!("the request didn't come back: {reply:?}")
    };
    let from = Some(first.to_owned());
    start(&state, second.into(), prompt, choice, from, None, None)
        .await
        .unwrap();
    let task = state.get_task(second).unwrap();
    let options = task.facets.get(OPTIONS);
    assert!(
        options.is_none_or(|options| options["permissions"] != "off"),
        "{options:?}"
    );
}

/// Second look at start-fixes. The work of a closed session may already be done, so only Enter
/// sends its request again.
#[tokio::test]
async fn second_look_resuming_a_session_without_a_conversation_sends_nothing_again() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut task = working(&state);
    task.state = TaskState::Exited;
    task.facets.remove(NATIVE_SESSION_FACET);
    state.hold_tasks().upsert(task);
    let said = resume(&state, "one").await;
    let asked = rex.lock().unwrap().clone();
    assert!(opens(&asked).is_empty(), "{said:?}: {asked:?}");
    assert!(said.unwrap_err().1.contains("Closed"));
}

/// Second look at start-fixes. "Enter starts it again" needs something to start.
#[tokio::test]
async fn second_look_closed_never_offers_an_empty_request() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let id = vapor_proto::SessionId("wrapper".into());
    let login = AccountId("codex:a".into());
    let request = vapor_proto::AdoptSessionRequest {
        session_id: id.clone(),
        pid: 0,
        host_id: None,
        provider: ProviderKind::Codex,
        account_id: login.clone(),
        cwd: "/".into(),
        rex_block: None,
        rex_session: None,
        // Nobody typed anything, so Codex has no conversation.
        native_session_id: None,
    };
    let task = state
        .adopt_with_options(request, Choices::default())
        .await
        .unwrap();
    let end = PoolEvent::SessionEnded {
        session_id: id,
        account_id: login,
        provider: ProviderKind::Codex,
        cwd: "/".into(),
        exit_code: 0,
        transcript_path: None,
        duration_secs: 5,
    };
    state.hold_tasks().apply_pool_event(&end, 1).unwrap();
    let found = super::super::sessions::find_closed(&state, String::new());
    let HomeReply::Found { sessions, .. } = found.await.unwrap() else {
        panic!("no list")
    };
    assert!(!sessions.iter().any(|session| session.id == task.id));
    assert_eq!(super::super::sessions::read(&state, &[]).4, 0);
    assert!(open(&state, task.id, None).await.is_err());
}

// [prompt.start] [approvals.judge]
#[tokio::test]
async fn an_inferred_checkout_must_still_be_the_trusted_one_at_enter() {
    use vapor_proto::home::{Home, HomeRequest, Target};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    let path = home.join("src/orchard.test");
    fs::create_dir_all(path.join(".git")).unwrap();
    let folder = path.canonicalize().unwrap().to_str().unwrap().to_owned();
    let root = home.join("logins/codex");
    fs::create_dir_all(&root).unwrap();
    let trust = |level: &str| {
        fs::write(
            root.join("config.toml"),
            format!(
                r#"[projects."{folder}"]
trust_level="{level}"
"#
            ),
        )
        .unwrap()
    };
    let projects = || super::super::projects::list(&state);
    assert!(projects().is_empty());
    trust("trusted");
    let original = projects().pop().unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    let request = |project, folder| HomeRequest::StartInProject {
        key: id.into(),
        prompt: "Fix orchard.test".into(),
        project: Box::new(project),
        choice: Choice {
            folder: Some(folder),
            target: Target::Model(Family::Fable),
            ..Home::empty().choices.default
        },
        instead_of: None,
    };
    let refused = async |req| {
        assert!(matches!(
            crate::home::carry_out(&state, req).await,
            HomeReply::Refused { .. }
        ));
        assert!(state.get_task(id).is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
    };
    refused(request(original.clone(), "/".into())).await;
    trust("untrusted");
    refused(request(original.clone(), folder.clone())).await;
    trust("trusted");
    fs::rename(path.join(".git"), path.join("old")).unwrap();
    fs::create_dir(path.join(".git")).unwrap();
    refused(request(original, folder.clone())).await;
    let req = request(projects().pop().unwrap(), folder.clone());
    let started = HomeReply::Started { id: id.into() };
    assert_eq!(crate::home::carry_out(&state, req.clone()).await, started);
    assert_eq!(state.get_task(id).unwrap().cwd, folder);
    trust("untrusted");
    assert_eq!(crate::home::carry_out(&state, req).await, started);
    let retry = HomeRequest::Start {
        key: "1123456789abcdef0123456789abcdef".into(),
        prompt: "Fix orchard.test".into(),
        from: Some(id.into()),
        choice: Choice {
            folder: Some(folder),
            target: Target::Model(Family::Fable),
            ..Home::empty().choices.default
        },
        instead_of: None,
    };
    assert!(matches!(
        crate::home::carry_out(&state, retry).await,
        HomeReply::Refused {
            why: Refusal::Changed,
            ..
        }
    ));
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

mod reviewed_openrouter {
    use super::*;
    use crate::http::Peer;
    use axum::body::{Body, to_bytes};
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use vapor_proto::home::{ACT, HomeRequest, OpenRouterReview};

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn screen(state: &DaemonState) -> axum::Router {
        let profile = state
            .effective_home_dir()
            .join(".local/share/vapor-opencode");
        fs::create_dir_all(&profile).unwrap();
        fs::write(
            profile.join("allowance.json"),
            r#"{"connection":"fixture"}"#,
        )
        .unwrap();
        state.set_local_token("person".into());
        crate::http::router(state.clone())
    }

    fn request(family: Family, model: &str, folder: &str) -> Value {
        let model: OpenRouterModel = model.to_owned().try_into().unwrap();
        json!(HomeRequest::StartOpenRouter {
            key: KEY.into(),
            prompt: "Look around".into(),
            choice: Choice {
                target: Target::Model(family),
                openrouter_model: (family == Family::OpenRouter).then(|| model.clone()),
                folder: Some(folder.into()),
                login: None,
                effort: None,
                ultra: false,
            },
            review: Some(OpenRouterReview {
                fallback: false,
                model,
                terms: [7; 32],
                permissions: vapor_proto::session_approval::PermissionMode::Review,
                continue_turns: false,
            }),
            project: None,
        })
    }

    async fn send(
        app: &axum::Router,
        body: &Value,
        peer: Option<Peer>,
        token: &str,
    ) -> Result<HomeReply, StatusCode> {
        let mut req = Request::post(ACT)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(peer) = peer {
            req.extensions_mut().insert(ConnectInfo(peer));
        }
        let reply = app.clone().oneshot(req).await.unwrap();
        if !reply.status().is_success() {
            return Err(reply.status());
        }
        let bytes = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        Ok(serde_json::from_slice(&bytes).unwrap())
    }

    async fn enter(app: &axum::Router, body: &Value) -> HomeReply {
        send(app, body, Some(Peer::Process(std::process::id())), "person")
            .await
            .unwrap()
    }

    // [screen.person-only] [limit.other-client] Changing future paid starts
    // requires the same local connection as reviewing a single paid start.
    #[tokio::test]
    async fn paid_fallback_requires_the_persons_screen_and_current_terms() {
        use vapor_proto::home::DefaultEdit;
        use vapor_providers::opencode::wallet::Wallet;
        let fake = FakeRex::new();
        let state = fake.daemon();
        state.set_local_token("person".into());
        let app = crate::http::router(state.clone());
        let home = state.clients_home().unwrap();
        let root = home.join(".local/share/vapor-opencode");
        vapor_os::private_file::create_dir(&root, true).unwrap();
        let wallet = Wallet::inspect(&root).unwrap();
        wallet
            .update(|ledger| {
                ledger.connection = Some("ab".repeat(16));
                Ok(())
            })
            .unwrap();
        let current = || wallet.snapshot().unwrap().settings().unwrap();
        let body = |edit| {
            json!(HomeRequest::ChangeDefault {
                revision: String::new(),
                edit
            })
        };
        let opt_in = body(DefaultEdit::PaidFallback {
            seen: current(),
            enabled: true,
        });
        let change = body(DefaultEdit::WeeklyAllowance {
            seen: current(),
            amount: "4".into(),
        });
        let (_, session) = state.tokens().issue("agent", "report").unwrap().unwrap();
        for request in [&opt_in, &change] {
            for peer in [None, Some(Peer::Unknown)] {
                assert_eq!(
                    send(&app, request, peer, "person").await,
                    Err(StatusCode::FORBIDDEN)
                );
            }
            assert_eq!(
                send(&app, request, Some(Peer::Process(1)), &session).await,
                Err(StatusCode::FORBIDDEN)
            );
            let replay = serde_json::from_value(request.clone()).unwrap();
            assert!(matches!(
                crate::home::carry_out(&state, replay).await,
                HomeReply::Refused { .. }
            ));
        }
        assert!(!current().enabled);
        assert_eq!(enter(&app, &change).await, HomeReply::Done);
        assert!(matches!(
            enter(&app, &opt_in).await,
            HomeReply::Refused { .. }
        ));
        assert!(!current().enabled);
        let allow = body(DefaultEdit::PaidFallback {
            seen: current(),
            enabled: true,
        });
        assert_eq!(enter(&app, &allow).await, HomeReply::Done);
        assert!(current().enabled);
        assert_eq!(current().weekly.as_deref(), Some("$4.00"));
    }

    // [screen.person-only] [prompt.start] A lost reply can only recover the original start.
    #[tokio::test]
    async fn the_persons_search_result_opens_one_pane_and_one_private_receipt() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let app = screen(&state);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let home = state.effective_home_dir();
        let start = request(Family::OpenRouter, "lab/coder", "/");
        let mut check = start.clone();
        check["review"] = Value::Null;
        let forbidden = Err(StatusCode::FORBIDDEN);
        assert_eq!(send(&app, &start, None, "person").await, forbidden);
        assert_eq!(
            send(&app, &start, Some(Peer::Unknown), "person").await,
            forbidden
        );
        let (_, session) = state.tokens().issue("agent", "report").unwrap().unwrap();
        assert_eq!(
            send(&app, &start, Some(Peer::Process(1)), &session).await,
            forbidden
        );
        assert!(matches!(
            crate::home::carry_out(&state, serde_json::from_value(start.clone()).unwrap()).await,
            HomeReply::Refused { .. }
        ));
        assert!(matches!(
            enter(&app, &check).await,
            HomeReply::Refused { .. }
        ));
        assert!(state.get_task(KEY).is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());

        state.connections_only_for_test(true);
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
        assert!(state.get_task(KEY).is_none());
        assert!(opens(&rex.lock().unwrap()).is_empty());
        state.connections_only_for_test(false);

        let started = HomeReply::Started { id: KEY.into() };
        let (first, retry) = tokio::join!(enter(&app, &start), enter(&app, &start));
        assert_eq!(first, started);
        assert_eq!(retry, started);
        let task = state.get_task(KEY).unwrap();
        assert_eq!(
            Started::of(&task).unwrap().release.as_deref(),
            Some("lab/coder")
        );
        assert!(!task.facets.contains_key(OPENING));
        assert_eq!(task.facets[OPTIONS]["permissions"], "review");
        assert_eq!(task.facets[OPTIONS]["retries"], false);
        assert!(
            !json!(task)
                .to_string()
                .contains(&start["review"]["terms"].to_string())
        );
        let review = serde_json::from_value(start["review"].clone()).unwrap();
        let claim = mission_receipts::claim_opencode(&home, KEY, Some(KEY), 71)
            .unwrap()
            .unwrap();
        assert!(claim.reviewed() && claim.matches(&task, &review, task.created_at_secs));
        claim.release().unwrap();

        // The active model can change before the retry arrives.
        let mut switched = task.clone();
        switched.account_id = Some(vapor_proto::AccountId(models::OPENCODE.into()));
        let mut original = super::session(KEY, "Look around");
        original.family = Family::OpenRouter;
        original.openrouter_model = Some(review.model.clone());
        let mut legacy = switched.clone();
        legacy.facets.insert(OPENROUTER_START.into(), true.into());
        assert!(confirm_start(&legacy, &original, None, Some(&review)).is_ok());
        let mut current = Started::new(Family::Glm, None);
        current.release = Some("z-ai/glm-5.3-flash".into());
        switched
            .facets
            .insert(Started::FACET.into(), json!(current));
        assert!(confirm_start(&switched, &original, None, Some(&review)).is_ok());
        original.openrouter_model = Some("z-ai/glm-5.3-flash".to_owned().try_into().unwrap());
        assert!(confirm_start(&switched, &original, None, None).is_err());

        // An earlier request is safe to look up after a policy change.
        state.connections_only_for_test(true);
        fs::remove_file(home.join(".local/share/vapor-opencode/allowance.json")).unwrap();
        for body in [&check, &start] {
            assert_eq!(enter(&app, body).await, started);
        }
        // Losing the first reply and looking up a new price for the
        // same draft must not give Home permission to try a new key.
        let mut repriced = start.clone();
        repriced["review"]["terms"][0] = json!(8);
        assert_eq!(enter(&app, &repriced).await, started);
        for (field, value) in [
            ("/prompt", json!("Another prompt")),
            ("/choice/folder", json!("/different")),
            ("/choice/openrouter_model", json!("lab/other")),
            ("/review/model", json!("lab/other")),
            ("/project", json!({"folder": "/", "identity":"other"})),
        ] {
            let mut other = start.clone();
            *other.pointer_mut(field).unwrap() = value;
            assert!(
                matches!(
                    enter(&app, &other).await,
                    HomeReply::Refused {
                        why: Refusal::Failed,
                        ..
                    }
                ),
                "{field}"
            );
        }
        assert!(
            mission_receipts::claim_opencode(&home, KEY, Some(KEY), 72)
                .unwrap()
                .is_none()
        );
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    }

    // [prompt.choice] [prompt.start] Recheck an inferred checkout and pin the named release.
    #[tokio::test]
    async fn a_named_model_requires_the_same_release_and_unbound_trusted_folder() {
        use vapor_providers::connections::{Edit, edit};
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let app = screen(&state);
        let rex = fake.serve(groups(), willing);
        until(&state, Rex::Connected).await;
        let home = state.effective_home_dir();
        let path = home.join("src/app");
        fs::create_dir_all(path.join(".git")).unwrap();
        let folder = path
            .canonicalize()
            .unwrap()
            .into_os_string()
            .into_string()
            .unwrap();
        let config = home.join("logins/codex/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            format!("[projects.\"{folder}\"]\ntrust_level=\"trusted\"\n"),
        )
        .unwrap();
        let project = crate::home::projects::list(&state).pop().unwrap();
        let model = "moonshotai/kimi-k3.1-pro";
        let mut start = request(Family::Kimi, model, &folder);
        start["project"] = json!(project);
        for (field, value) in [
            ("/choice/target", json!({"model":"local"})),
            ("/choice/target", json!("mission")),
            ("/choice/folder", json!("/")),
            ("/project/identity", json!("replaced")),
            ("/review/model", json!("lab/other")),
            ("/review/model", json!("moonshotai/kimi-k3")),
        ] {
            let mut other = start.clone();
            *other.pointer_mut(field).unwrap() = value;
            assert!(
                matches!(enter(&app, &other).await, HomeReply::Refused { .. }),
                "{field}"
            );
        }
        let selected = add_connection(&home, "work", "Tools");
        edit(
            &home,
            Edit::Bind {
                id: selected.id,
                path: path.clone(),
            },
        )
        .unwrap();
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused { .. }
        ));
        edit(&home, Edit::Unbind(path)).unwrap();
        assert!(opens(&rex.lock().unwrap()).is_empty());
        let started = HomeReply::Started { id: KEY.into() };
        assert_eq!(enter(&app, &start).await, started);
        let task = state.get_task(KEY).unwrap();
        assert_eq!(
            task.facets[vapor_proto::home::PROJECT_IDENTITY],
            project.identity
        );
        assert_eq!(Started::of(&task).unwrap().release.as_deref(), Some(model));
        // The daemon can go offline after the first attachment and miss
        // the wrapper's later report of the launch options.
        let mut recovered = task;
        let provider = recovered.provider;
        let native = "ses_abcdefghijklmnopqrstuvwxyz";
        crate::tasks::note_conversation(
            &mut recovered,
            provider,
            &AccountId(models::OPENCODE.into()),
            Some(native),
        );
        open_again(&mut recovered, "next", None);
        let resume = &recovered.facets[RESUME_FACET];
        assert_eq!(resume["id"], native);
        assert_eq!(resume["options"]["model"], model);
        assert!(resume.get("prompt").is_none());
        fs::remove_file(config).unwrap();
        assert_eq!(enter(&app, &start).await, started);
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    }

    // [prompt.start] Rex can refuse a recovered open while the first wrapper
    // is checking prices. Only that wrapper can still attach and spend.
    #[tokio::test]
    async fn a_refusal_while_the_paid_pane_holds_the_claim_keeps_the_original_key() {
        let fake = FakeRex::new();
        let state = fake.daemon();
        let app = screen(&state);
        let home = state.effective_home_dir();
        let (send_claim, claimed) = std::sync::mpsc::channel();
        let rex = fake.serve(groups(), move |ask| {
            if ask["run"] != "open" {
                return willing(ask);
            }
            let claim = mission_receipts::claim_opencode(&home, KEY, Some(KEY), 71)
                .unwrap()
                .unwrap();
            send_claim.send(claim).unwrap();
            Some(json!({"no":"code=bad_request"}))
        });
        until(&state, Rex::Connected).await;
        let mut start = request(Family::OpenRouter, "lab/coder", "/");
        let uncertain = HomeReply::Refused {
            why: Refusal::Rex,
            say: UNCLEAR.into(),
        };
        assert_eq!(enter(&app, &start).await, uncertain);
        let claim = claimed.try_recv().unwrap();
        assert!(claim.reviewed());
        assert!(starting(&state.get_task(KEY).unwrap()));
        assert_eq!(enter(&app, &start).await, uncertain);
        start["review"] = Value::Null;
        settle_timeout(&state, KEY, None).await;
        assert_eq!(enter(&app, &start).await, uncertain);
        // A concurrent fork can keep the claim locked after close.
        claim.release().unwrap();
        settle_timeout(&state, KEY, None).await;
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    }

    // [prompt.start] A failed start needs the person to review a fresh request.
    #[tokio::test]
    async fn a_refused_pane_cannot_rearm_or_change_into_an_ordinary_start() {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let app = screen(&state);
        let rex = fake.serve(groups(), |ask| {
            if ask["run"] == "open" {
                Some(json!({"no":"code=bad_request"}))
            } else {
                willing(ask)
            }
        });
        until(&state, Rex::Connected).await;
        let mut start = request(Family::OpenRouter, "lab/coder", "/");
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
        assert!(mission_receipts::fenced(&state.effective_home_dir(), KEY));
        let original = state.get_task(KEY).unwrap();
        assert_eq!(original.state, TaskState::Failed);
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
        start["review"] = Value::Null;
        assert!(matches!(
            enter(&app, &start).await,
            HomeReply::Refused {
                why: Refusal::Changed,
                ..
            }
        ));
        assert!(begin(&state, session(KEY, "Different")).await.is_err());
        assert_eq!(state.get_task(KEY).unwrap(), original);
        assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    }
}

// [prompt.default] [settings.now]
#[tokio::test]
async fn personal_models_change_independently_of_home_and_require_the_reviewed_payer() {
    use vapor_proto::home::{DefaultEdit, HomeReply, HomeRequest};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    let work = add_connection(&home, "work", "Tools");
    let snapshot = || crate::home::read(&state).choices;
    let update = |edit| HomeRequest::ChangeDefault {
        revision: snapshot().personal.revision,
        edit,
    };
    let apply = |edit| crate::home::carry_out(&state, update(edit));
    let sol = |previous| DefaultEdit::Model {
        client: Client::Codex,
        model: Some(Family::Sol),
        effort: Some(Effort::Low),
        ultra: false,
        previous,
    };
    let old = update(sol(None));
    assert_eq!(
        apply(DefaultEdit::Home {
            client: Some(Client::Claude)
        })
        .await,
        HomeReply::Done
    );
    assert!(matches!(
        crate::home::carry_out(&state, old).await,
        HomeReply::Refused { .. }
    ));
    assert_eq!(apply(sol(None)).await, HomeReply::Done);
    let before = snapshot();
    assert_eq!(before.default.target, Target::Model(Family::Opus));
    assert_eq!(before.personal.models, [Family::Sol]);
    assert_eq!(
        apply(DefaultEdit::Connection {
            selection: work.clone(),
            previous: None,
            folder: None
        })
        .await,
        HomeReply::Done
    );
    assert!(matches!(apply(sol(None)).await, HomeReply::Refused { .. }));
    let paid = snapshot();
    let reviewed = paid.connection_policy.defaults[&ProviderKind::Codex].clone();
    assert!(reviewed.matches(&work));
    assert_eq!(paid.personal, before.personal);
    assert_eq!(apply(sol(Some(reviewed))).await, HomeReply::Done);
    assert!(snapshot().connection_policy.defaults.is_empty());
    assert_eq!(
        apply(DefaultEdit::ResetEffort {
            family: Family::Sol
        })
        .await,
        HomeReply::Done
    );
    let next = snapshot();
    assert_eq!(next.personal.models, [Family::Sol]);
    assert!(next.efforts.is_empty());
    assert_eq!(next.personal.home, Some(Client::Claude));
    assert!(next.recent.is_empty());
}

#[tokio::test]
async fn missing_offers_leave_the_saved_family_intact_and_reject_stale_edits() {
    use vapor_proto::home::{DefaultEdit, HomeReply, HomeRequest};
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let config = state.effective_home_dir().join(".config/vapor/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        "[defaults]\nhome='codex'\ncodex='sol'\nclaude='sonnet'\n",
    )
    .unwrap();
    let mut rows = models::read(&state);
    let offered = models::choices_for(&state, &rows);
    assert_eq!(offered.default.target, Target::Model(Family::Sol));
    for row in &mut rows {
        row.models.retain(|m| m.family != Family::Sol);
    }
    let temporary = models::choices_for(&state, &rows);
    assert_eq!(temporary.default.target, Target::Model(Family::Astra));
    assert_eq!(temporary.personal, offered.personal);
    let edit = |client, model| HomeRequest::ChangeDefault {
        revision: offered.personal.revision.clone(),
        edit: DefaultEdit::Model {
            client,
            model: Some(model),
            effort: None,
            ultra: false,
            previous: None,
        },
    };
    for bad in [
        edit(Client::Claude, Family::Sol),
        edit(Client::Antigravity, Family::Carbon),
        edit(Client::OpenCode, Family::DeepSeek),
    ] {
        assert!(matches!(
            crate::home::carry_out(&state, bad).await,
            HomeReply::Refused { .. }
        ));
    }
    let bad = "[defaults]\ncodex='opus'\nclaude='sonnet'\n";
    fs::write(&config, bad).unwrap();
    let choices = models::choices(&state);
    assert!(choices.personal.problems.contains_key(&Client::Codex));
    assert_eq!(choices.default.target, Target::Model(Family::Astra));
    assert!(choices.personal.models.contains(&Family::Sonnet));
    assert_eq!(fs::read_to_string(&config).unwrap(), bad);
    let bad = format!("{bad}home='claude'\n");
    fs::write(&config, &bad).unwrap();
    let choices = models::choices(&state);
    assert!(choices.personal.problems.contains_key(&Client::Codex));
    assert_eq!(choices.default.target, Target::Model(Family::Sonnet));
    assert_eq!(fs::read_to_string(config).unwrap(), bad);
}

// [sessions.open] A fast wrapper can report its block before Rex acknowledges the opening.
#[test]
fn only_the_opened_block_gets_its_group_and_reopening_retires_the_result() {
    let mut task = crate::home::sessions::tests::task("a");
    task.rex_block = Some("original".into());
    note_opening(&mut task, "ignored", "another");
    assert!(task.rex_session.is_empty());
    note_opening(&mut task, "group", "original");
    assert_eq!(task.rex_session, "group");
    task.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({"id":CONVERSATION,"provider":"claude","account_id":"claude:a"}),
    );
    crate::home::finish::mark(&mut task, 30, [1; 32]);
    open_again(&mut task, "other", None);
    assert!(!task.facets.contains_key(crate::home::finish::FACET));
    assert_eq!(task.facets[RESUME_FACET]["id"], CONVERSATION);
    assert!(task.facets[RESUME_FACET].get("prompt").is_none());
}
