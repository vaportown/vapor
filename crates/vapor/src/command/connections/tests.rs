// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::connection::{Bound, Source};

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
        managed: true,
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
    assert!(preview(&catalog, Some("unknown"), true, true).is_err());
}

// [usage.actions] [prompt.choice]
#[test]
fn an_agent_cannot_grant_revoke_or_reassign_access() {
    let home = tempfile::tempdir().unwrap();
    for line in [ADD, "remove work", "bind work .", "unbind ."] {
        let (action, json) = command(&format!("{line} --json")).unwrap();
        assert!(json);
        assert_eq!(
            execute(home.path(), action, json, false).unwrap_err(),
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
        managed: true,
        connections: vec![Bound {
            connection,
            revision: "v1".into(),
        }],
        projects: Default::default(),
    };
    let explain = |catalog: &Catalog, cwd: &Path| -> Value {
        let output = here(catalog, cwd, true, false).unwrap();
        assert!(!output.contains("WORK_API_KEY"));
        assert!(!output.contains(root.to_str().unwrap()));
        serde_json::from_str(&output).unwrap()
    };
    let free = explain(&catalog, &child);
    assert_eq!(free["managed"], true);
    assert_eq!(free["connection"], Value::Null);
    assert_eq!(free["command"], Value::Null);
    catalog.projects.insert(root.clone(), "work".into());
    let bound = explain(&catalog, &child);
    assert_eq!(bound["connection"]["id"], "work");
    assert_eq!(bound["connection"]["switching"], "pinned");
    assert_eq!(bound["connection"]["payer"], "Work");
    assert_eq!(bound["command"], "vapor agy");
    assert_eq!(bound["inherited"], true);
    assert_eq!(explain(&catalog, &root)["inherited"], false);
    for person in [false, true] {
        let text = here(&catalog, &child, false, person).unwrap();
        assert_eq!(text.contains(root.to_str().unwrap()), person);
        assert!(text.contains("vapor agy") && text.contains("Work"));
        assert!(!text.contains("unbind"));
    }
    catalog.managed = false;
    assert!(
        here(&catalog, &root, false, true)
            .unwrap()
            .contains("vapor connections unbind")
    );
    catalog.projects.insert(child.clone(), "missing".into());
    assert!(here(&catalog, &child, true, false).is_err());
}

#[test]
fn only_a_person_can_enter_setup_and_scripts_never_prompt() {
    assert!(command("add --json").is_err());
    assert!(command("here work").is_err());
    let (action, json) = command("add").unwrap();
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        execute(temp.path(), action, json, false).unwrap_err(),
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
