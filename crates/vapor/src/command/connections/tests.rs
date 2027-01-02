// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::connection::{Bound, ConnectionDefault, Policy, Source};

fn command(line: &str) -> Result<(Action, bool), String> {
    parse(
        &line
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    )
}

const ADD: &str =
    "add work --source codex-api --model gpt-5 --payer Work --credential-env WORK_API_KEY";

// [usage.actions]
#[test]
fn the_help_example_creates_a_reference_and_previews_no_credential_or_profile() {
    let (Action::Change(edit), json) = command(ADD).unwrap() else {
        panic!()
    };
    let Edit::Add(mut connection) = *edit else {
        panic!()
    };
    assert!(!json);
    assert_eq!(connection.source, Source::CodexApi);
    assert_eq!(connection.credential_env.as_deref(), Some("WORK_API_KEY"));
    connection.profile = Some("private-name".into());
    let catalog = Catalog {
        policy: Policy {
            managed: true,
            ..Policy::default()
        },
        connections: vec![Bound {
            connection,
            revision: "selected-version".into(),
        }],
        projects: [("/example/team".into(), "work".into())].into(),
    };
    for person in [false, true] {
        for json in [false, true] {
            let output = preview(&catalog, Some("work"), json, person).unwrap();
            assert!(output.contains("Work"));
            assert_eq!(output.contains("selected-version"), json);
            assert_eq!(output.contains("vapor codex --connection work"), !json);
            assert_eq!(output.contains("/example/team"), person);
            assert!(!output.contains("WORK_API_KEY") && !output.contains("private-name"));
        }
    }
    let list: Value = serde_json::from_str(&preview(&catalog, None, true, true).unwrap()).unwrap();
    assert_eq!(list["managed"], true);
    assert_eq!(list["connections"][0]["source"], "codex-api");
    assert_eq!(list["connections"][0]["switching"], "pinned");
    assert!(
        !preview(&catalog, Some("work"), false, true)
            .unwrap()
            .contains("vapor connections default")
    );
    assert!(preview(&catalog, Some("unknown"), true, true).is_err());
}

// [usage.actions] [prompt.choice]
#[test]
fn an_agent_cannot_grant_revoke_or_reassign_access() {
    let home = tempfile::tempdir().unwrap();
    for line in [
        ADD,
        "remove work",
        "bind work .",
        "unbind .",
        "default work",
        "forget codex",
    ] {
        let (action, json) = command(&format!("{line} --json")).unwrap();
        assert!(json);
        assert_eq!(
            execute(home.path(), action, json, false, None).unwrap_err(),
            PERSON
        );
    }
    assert!(!home.path().join(".config").exists());
}

#[test]
fn malformed_or_duplicate_options_never_echo_inputs() {
    for suffix in [
        "--key synthetic-input",
        "--credential-env synthetic-input",
        "--profile synthetic-input --profile other",
        "--command=synthetic-input",
        "--payer=synthetic-input",
        "--json --json",
        "--location",
    ] {
        let error = command(&format!("{ADD} {suffix}")).err().unwrap();
        assert!(!error.contains("synthetic-input"));
    }
    for invalid in [
        "show",
        "bind",
        "unbind a b",
        "list --payer Work",
        "remove work extra",
        "default",
        "default work --model gpt-5",
        "default work extra",
        "forget",
        "forget work",
        "forget codex extra",
    ] {
        assert!(command(invalid).is_err());
    }
}

// [usage.actions] [prompt.choice]
#[test]
fn here_explains_the_required_client_without_disclosing_other_folders() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap();
    let child = root.join("service");
    std::fs::create_dir(&child).unwrap();
    let (Action::Change(change), _) = command(ADD).unwrap() else {
        panic!()
    };
    let Edit::Add(mut connection) = *change else {
        panic!()
    };
    connection.source = Source::AgyGemini;
    let mut catalog = Catalog {
        policy: Policy {
            managed: true,
            ..Policy::default()
        },
        connections: vec![Bound {
            connection,
            revision: "v1".into(),
        }],
        projects: Default::default(),
    };
    let explain = |catalog: &Catalog, cwd: &Path| -> Value {
        let output = here(catalog, cwd, true, false, &Models::default()).unwrap();
        assert!(!output.contains("WORK_API_KEY"));
        assert!(!output.contains(root.to_str().unwrap()));
        serde_json::from_str(&output).unwrap()
    };
    let free = explain(&catalog, &child);
    assert_eq!(free["managed"], true);
    assert_eq!(free["connection"], Value::Null);
    assert_eq!(free["command"], Value::Null);
    assert_eq!(free["clients"]["codex"]["route"], "login");
    assert_eq!(free["clients"]["agy"]["command"], "vapor agy");
    for client in ProviderKind::ALL {
        let start = &free["clients"][client.command()];
        assert_eq!(start["route"], "login");
        assert_eq!(start["command"], format!("vapor {}", client.command()));
        assert!(start["subscription"].is_object());
    }
    let text = here(&catalog, &child, false, false, &Models::default()).unwrap();
    assert!(text.contains("vapor grok  Subscription"));
    catalog.projects.insert(root.clone(), "work".into());
    let bound = explain(&catalog, &child);
    assert_eq!(bound["connection"]["id"], "work");
    assert_eq!(bound["connection"]["switching"], "pinned");
    assert_eq!(bound["connection"]["payer"], "Work");
    assert_eq!(bound["command"], "vapor agy");
    assert_eq!(bound["clients"]["agy"]["route"], "folder");
    assert_eq!(bound["clients"]["codex"]["route"], "blocked");
    assert_eq!(bound["clients"]["codex"]["subscription"], Value::Null);
    assert_eq!(bound["clients"]["agy"]["subscription"], Value::Null);
    assert_eq!(bound["clients"]["codex"]["command"], Value::Null);
    assert_eq!(bound["clients"]["grok"]["route"], "blocked");
    assert_eq!(bound["clients"]["grok"]["subscription"], Value::Null);
    assert_eq!(bound["clients"]["grok"]["command"], Value::Null);
    assert_eq!(bound["inherited"], true);
    assert_eq!(explain(&catalog, &root)["inherited"], false);
    for person in [false, true] {
        let text = here(&catalog, &child, false, person, &Models::default()).unwrap();
        assert_eq!(text.contains(root.to_str().unwrap()), person);
        assert!(text.contains("vapor agy") && text.contains("Work"));
        assert!(!text.contains("unbind"));
    }
    catalog.policy.managed = false;
    assert!(
        here(&catalog, &root, false, true, &Models::default())
            .unwrap()
            .contains("vapor connections unbind")
    );
    catalog.projects.insert(child.clone(), "missing".into());
    assert!(here(&catalog, &child, true, false, &Models::default()).is_err());
}

// [usage.actions] [sessions.by-hand]
#[test]
fn no_folder_binding_does_not_imply_a_subscription() {
    let home = tempfile::tempdir().unwrap();
    let (Action::Change(change), _) = command(ADD).unwrap() else {
        panic!()
    };
    let Edit::Add(connection) = *change else {
        panic!()
    };
    let mut catalog = Catalog {
        policy: Policy {
            managed: true,
            managed_preferences: true,
            connections_only: true,
            ..Policy::default()
        },
        connections: vec![Bound {
            connection,
            revision: "v1".into(),
        }],
        projects: Default::default(),
    };
    let inspect = |catalog: &Catalog| -> Value {
        let json = here(catalog, home.path(), true, false, &Models::default()).unwrap();
        assert!(!json.contains("WORK_API_KEY"));
        assert!(!json.contains(home.path().to_str().unwrap()));
        serde_json::from_str(&json).unwrap()
    };
    let strict = inspect(&catalog);
    assert_eq!(strict["connection"], Value::Null);
    assert_eq!(strict["connections_only"], true);
    assert_eq!(strict["clients"]["codex"]["route"], "choose");
    assert_eq!(strict["clients"]["codex"]["subscription"], Value::Null);
    assert_eq!(strict["clients"]["codex"]["command"], Value::Null);
    assert_eq!(strict["clients"]["claude"]["route"], "unavailable");
    assert_eq!(strict["clients"]["grok"]["route"], "unavailable");
    assert_eq!(strict["clients"]["grok"]["subscription"], Value::Null);
    assert_eq!(strict["clients"]["grok"]["command"], Value::Null);
    assert!(
        preview(&catalog, Some("work"), false, true)
            .unwrap()
            .contains("vapor connections default work")
    );
    assert!(
        !preview(&catalog, Some("work"), false, false)
            .unwrap()
            .contains("vapor connections default work")
    );
    assert!(
        !here(&catalog, home.path(), false, true, &Models::default())
            .unwrap()
            .contains("--subscription")
    );
    for (admin, route) in [(true, "admin_default"), (false, "personal_default")] {
        catalog.policy.defaults.insert(
            ProviderKind::Codex,
            ConnectionDefault {
                id: "work".into(),
                revision: "v1".into(),
                admin,
                stale: false,
            },
        );
        let decision = inspect(&catalog);
        assert_eq!(decision["connection"], Value::Null);
        let codex = &decision["clients"]["codex"];
        assert_eq!(codex["route"], route);
        assert_eq!(codex["command"], "vapor codex");
        assert_eq!(codex["connection"]["payer"], "Work");
        assert_eq!(codex["connection"]["model"], "gpt-5");
        let one: Value =
            serde_json::from_str(&preview(&catalog, Some("work"), true, false).unwrap()).unwrap();
        assert_eq!(one["connection"]["default"], route);
        let list: Value =
            serde_json::from_str(&preview(&catalog, None, true, false).unwrap()).unwrap();
        assert_eq!(list["connections"][0]["default"], route);
        let text = here(&catalog, home.path(), false, true, &Models::default()).unwrap();
        assert!(text.contains("Work") && text.contains("gpt-5"));
    }
    catalog.policy.connections_only = false;
    assert_eq!(
        inspect(&catalog)["clients"]["codex"]["route"],
        "personal_default"
    );
    let mixed = here(&catalog, home.path(), false, true, &Models::default()).unwrap();
    assert!(mixed.contains("--subscription") && mixed.contains("Your default"));
    let path = home.path().join(".config/vapor/config.toml");
    vapor_telemetry::fsutil::write_private_atomic(&path, b"[defaults]\ncodex='sol'\n").unwrap();
    let preferences = Models::read(home.path(), None);
    let summary = here(&catalog, home.path(), true, false, &preferences).unwrap();
    let summary: Value = serde_json::from_str(&summary).unwrap();
    let start = &summary["clients"]["codex"];
    assert_eq!(start["connection"]["model"], "gpt-5");
    assert_eq!(start["subscription"]["preferred_model"], "sol");
    assert_eq!(start["subscription"]["available_model"], Value::Null);
    assert_eq!(start["subscription"]["reason"], "unverified");
    let mixed = here(&catalog, home.path(), false, true, &preferences).unwrap();
    assert!(mixed.contains("gpt-5") && mixed.contains("Sol") && mixed.contains("--subscription"));
    catalog
        .projects
        .insert(home.path().canonicalize().unwrap(), "work".into());
    assert_eq!(inspect(&catalog)["clients"]["codex"]["route"], "folder");
    assert_eq!(inspect(&catalog)["clients"]["claude"]["route"], "blocked");
    catalog.projects.clear();
    catalog
        .policy
        .defaults
        .get_mut(&ProviderKind::Codex)
        .unwrap()
        .stale = true;
    let changed = inspect(&catalog);
    assert_eq!(changed["clients"]["codex"]["route"], "stale");
    assert_eq!(changed["clients"]["codex"]["connection"], Value::Null);
    assert_eq!(changed["clients"]["claude"]["route"], "login");
    let list: Value = serde_json::from_str(&preview(&catalog, None, true, false).unwrap()).unwrap();
    assert_eq!(list["stale_defaults"], json!(["codex"]));
    assert!(list["connections"][0].get("default").is_none());
    assert!(
        here(&catalog, home.path(), false, true, &Models::default())
            .unwrap()
            .contains("vapor connections forget codex")
    );
}

// [usage.actions]
#[test]
fn forget_names_the_client_even_if_the_connection_was_removed() {
    assert!(command("forget grok").is_err());
    for (name, client) in [
        ("codex", ProviderKind::Codex),
        ("claude", ProviderKind::Claude),
        ("agy", ProviderKind::Antigravity),
    ] {
        let (Action::Forget(parsed), json) = command(&format!("forget {name} --json")).unwrap()
        else {
            panic!()
        };
        assert_eq!(parsed, client);
        assert!(json);
    }
}

#[test]
fn only_a_person_can_enter_setup_and_scripts_never_prompt() {
    assert!(command("add --json").is_err());
    assert!(command("here work").is_err());
    let (action, json) = command("add").unwrap();
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        execute(temp.path(), action, json, false, None).unwrap_err(),
        PERSON
    );
    assert!(!temp.path().join(".config").exists());
}

// [usage.actions]
#[test]
fn the_guided_choices_validate_before_confirmation_and_never_launch() {
    let examples = [
        ("1", "WORK_API_KEY", Source::CodexApi),
        ("2", "WORK_API_KEY", Source::ClaudeApi),
        ("3", "WORK_API_KEY", Source::AgyGemini),
        (
            "4",
            "https://example.test/v1\nteam\nWORK_API_KEY",
            Source::CodexProvider,
        ),
        (
            "5",
            "https://example.test\nWORK_API_KEY",
            Source::ClaudeGateway,
        ),
        ("6", "team\nus-east-1", Source::Bedrock),
        ("7", "team\nus-east5\n-", Source::Vertex),
        ("8", "team\nWORK_API_KEY", Source::Foundry),
        ("9", "team\nglobal\nADC_FILE", Source::AgyAdc),
    ];
    for (number, fields, expected) in examples {
        let answers = format!("{number}\nwork\nmodel-1\nWork\n{fields}\n");
        for confirm in ["", "\n", "n\n", "yes\n"] {
            let mut out = Vec::new();
            let selection = setup::ask(format!("{answers}{confirm}").as_bytes(), &mut out).unwrap();
            assert_eq!(
                selection.as_ref().map(|c| c.source),
                (confirm == "yes\n").then_some(expected)
            );
            let output = String::from_utf8(out).unwrap();
            let summary = output.split("work · ").nth(1).unwrap();
            assert!(summary.contains("model-1"));
            if expected == Source::CodexProvider {
                assert!(summary.contains("gateway"));
            }
        }
        for (i, _) in answers.match_indices('\n') {
            assert!(
                setup::ask(&answers.as_bytes()[..=i], Vec::new())
                    .unwrap()
                    .is_none()
            );
        }
    }
    for input in ["unknown\n", "1\nwork\ngpt-5\nWork\nwrong-input\nyes\n"] {
        let mut out = Vec::new();
        let error = setup::ask(input.as_bytes(), &mut out).unwrap_err();
        assert!(!error.contains("wrong-input"));
        assert!(!String::from_utf8(out).unwrap().contains("wrong-input"));
    }
}
