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
            assert!(output.contains("Work") && output.contains("selected-version"));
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
