// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use serde_json::json;
use tempfile::tempdir;
use vapor_proto::ProviderKind::{Antigravity, Claude, Codex};

// [usage.actions] [sessions.by-hand]
#[test]
fn the_managed_guide_works_in_two_clones_without_folder_rules_or_credentials() {
    let docs = include_str!("../../../../docs/connections.md");
    let example = docs
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let config: Config = serde_json::from_str(example).unwrap();
    let dir = tempdir().unwrap();
    let team = effective(dir.path(), Some(config)).unwrap();
    assert!(team.projects.is_empty());
    for clone in ["work", "other"] {
        let cwd = dir.path().join(clone);
        fs::create_dir(&cwd).unwrap();
        for (client, id) in [(Codex, "dev"), (Claude, "ops")] {
            assert!(matches!(team.decide(&cwd, client, None).unwrap(),
                Decision::Default(c) if c.connection.id == id));
            assert!(!team.policy.can_remember(client));
        }
        assert!(matches!(
            team.decide(&cwd, Antigravity, None).unwrap(),
            Decision::Unavailable
        ));
        assert!(team.allow_ordinary(&cwd).is_err());
    }
    assert!(!dir.path().join(".config").exists());
}

fn declaration() -> serde_json::Value {
    json!({"version":2,"connections_only":true,
        "connections":[
            {"id":"api", "source":"codex-api", "model":"code", "payer":"Team", "credential_env":"EXAMPLE_KEY"},
            {"id":"other", "source":"codex-api", "model":"code", "payer":"Other", "credential_env":"SECOND_KEY"},
            {"id":"plans", "source":"claude-api", "model":"text", "payer":"Team", "credential_env":"CLAUDE_KEY"}
        ],"defaults":{"codex":"api"}})
}

fn system(value: &serde_json::Value) -> Result<Option<Config>, String> {
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|_| INVALID.into())
}

// [usage.actions]
#[test]
fn a_team_needs_no_paths_and_a_different_client_is_never_a_fallback() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let value = declaration();
    let admin = effective(root, system(&value).unwrap()).unwrap();
    assert!(admin.policy.managed && admin.policy.connections_only);
    assert!(!admin.policy.can_remember(Codex));
    assert!(admin.policy.can_remember(Claude));
    assert!(admin.allow_ordinary(root).is_err());
    assert!(
        matches!(admin.decide(root, Codex, None).unwrap(), Decision::Default(c) if c.connection.id=="api")
    );
    assert!(matches!(
        admin.decide(root, Claude, None).unwrap(),
        Decision::Choose
    ));
    assert!(matches!(
        admin.decide(root, Antigravity, None).unwrap(),
        Decision::Unavailable
    ));
    assert!(matches!(
        admin.decide(root, Codex, Some("other")).unwrap(),
        Decision::Explicit(_)
    ));
    assert!(admin.decide(root, Claude, Some("api")).is_err());
    assert!(admin.clone().select(root, Claude, None).is_err());
    assert!(admin.clone().select(root, Antigravity, None).is_err());
    let mut mixed = value.clone();
    mixed["connections_only"] = json!(false);
    let mut catalog = effective(root, system(&mixed).unwrap()).unwrap();
    assert!(catalog.allow_ordinary(root).is_ok());
    assert!(catalog.policy.can_remember(Claude));
    assert!(matches!(
        catalog.decide(root, Claude, None).unwrap(),
        Decision::Login
    ));
    assert_eq!(
        catalog
            .clone()
            .select(root, Codex, None)
            .unwrap()
            .unwrap()
            .connection
            .id,
        "api"
    );
    catalog
        .projects
        .insert(root.canonicalize().unwrap(), "other".into());
    assert!(
        matches!(catalog.decide(root, Codex, None).unwrap(),Decision::Folder(c) if c.connection.id=="other")
    );
    assert!(catalog.allow_ordinary(root).is_err());
    assert!(catalog.decide(root, Codex, Some("api")).is_err());
    assert!(catalog.decide(root, Claude, Some("plans")).is_err());
}

// [usage.actions]
#[test]
fn invalid_policy_and_duplicate_default_keys_cannot_enable_logins() {
    let root = tempdir().unwrap();
    let input = declaration();
    for (field, bad) in [
        ("connections_only", json!(null)),
        ("connections_only", json!("yes")),
        ("connections", json!([])),
        ("version", json!(1)),
        ("defaults", json!({"codex":"missing"})),
        ("defaults", json!({"codex":"plans"})),
        ("defaults", json!({"claude":null})),
        ("defaults", json!({"agy":"api"})),
        ("defaults", json!({"unknown":"api"})),
        ("defaults", json!(null)),
    ] {
        let mut value = input.clone();
        value[field] = bad;
        assert!(
            system(&value)
                .and_then(|s| effective(root.path(), s))
                .is_err(),
            "{field}"
        );
    }
    for (k, v) in [("codex", "\"other\""), ("connections_only", "false")] {
        let raw = input
            .to_string()
            .replace(&format!("\"{k}\":"), &format!("\"{k}\":{v},\"{k}\":"));
        assert!(serde_json::from_str::<Config>(&raw).is_err());
    }
    assert!(
        system(&input)
            .unwrap()
            .unwrap()
            .catalog(false, false)
            .is_err()
    );
    let mut v1 = input;
    v1["version"] = json!(1);
    v1.as_object_mut().unwrap().remove("defaults");
    v1.as_object_mut().unwrap().remove("connections_only");
    assert!(
        !effective(root.path(), system(&v1).unwrap())
            .unwrap()
            .policy
            .can_remember(Codex)
    );
    assert!(
        effective(root.path(), system(&v1).unwrap())
            .unwrap()
            .allow_ordinary(root.path())
            .is_ok()
    );
}

// [prompt.choice]
#[test]
fn personal_choices_pin_the_reviewed_revision_and_forget_works_even_after_removal() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let read = || effective(home, None).unwrap();
    let c: Connection = serde_json::from_value(declaration()["connections"][0].clone()).unwrap();
    let s = edit_with(home, Edit::Add(c), || Ok(None)).unwrap().unwrap();
    assert!(matches!(
        read().decide(home, Codex, None).unwrap(),
        Decision::Login
    ));
    change_default(home, Codex, Some(&s), || Ok(None)).unwrap();
    assert!(read().policy.defaults[&Codex].matches(&s));
    assert!(read().allow_ordinary(home).is_ok());
    let file = config_dir(home).unwrap().join(FILE);
    let mut cfg = personal(home).unwrap();
    cfg.connections[0].payer = "Different".into();
    replace(&file, &serde_json::to_vec(&cfg).unwrap()).unwrap();
    assert!(matches!(
        read().decide(home, Codex, None).unwrap(),
        Decision::Stale
    ));
    assert!(matches!(
        read().decide(home, Claude, None).unwrap(),
        Decision::Login
    ));
    assert!(change_default(home, Codex, Some(&s), || Ok(None)).is_err());
    cfg.connections.clear();
    replace(&file, &serde_json::to_vec(&cfg).unwrap()).unwrap();
    assert!(read().select(home, Codex, None).is_err());
    change_default(home, Codex, None, || Ok(None)).unwrap();
    assert!(matches!(
        read().decide(home, Codex, None).unwrap(),
        Decision::Login
    ));
}

// [usage.actions]
#[test]
fn admin_overrides_preference_without_rewriting_personal_declarations() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let mut value = declaration();
    let read = |v: &serde_json::Value| effective(home, system(v).unwrap()).unwrap();
    let folder = config_dir(home).unwrap().join("vapor");
    private_file::create_dir(&folder, true).unwrap();
    let personal = folder.join("connections.json");
    fs::write(&personal, "unrelated").unwrap();
    let start = read(&value);
    let other = start.connections[1].selection();
    let plans = start.connections[2].selection();
    assert!(change_default(home, Codex, Some(&other), || system(&value)).is_err());
    change_default(home, Claude, Some(&plans), || system(&value)).unwrap();
    assert!(read(&value).policy.defaults[&Claude].matches(&plans));
    value["connections"][2]["model"] = json!("new");
    assert!(matches!(
        read(&value).decide(home, Claude, None).unwrap(),
        Decision::Stale
    ));
    value["defaults"]["claude"] = json!("plans");
    assert!(read(&value).policy.defaults[&Claude].admin);
    assert!(!read(&value).policy.defaults[&Claude].stale);
    assert!(change_default(home, Claude, None, || system(&value)).is_err());
    assert_eq!(fs::read_to_string(&personal).unwrap(), "unrelated");
    value["defaults"].as_object_mut().unwrap().remove("claude");
    change_default(home, Claude, None, || system(&value)).unwrap();
    assert!(matches!(
        read(&value).decide(home, Claude, None).unwrap(),
        Decision::Choose
    ));
    let old = read(&value).connections[2].selection();
    let calls = std::cell::Cell::new(0);
    assert!(
        change_default(home, Claude, Some(&old), || {
            if calls.replace(1) == 0 {
                system(&value)
            } else {
                Ok(None)
            }
        })
        .is_err()
    );
    assert!(!read(&value).policy.defaults.contains_key(&Claude));
}

proptest! {
    // [usage.actions]
    #[test]
    fn strict_never_allows_a_login_or_a_mismatched_client(
        provider in prop_oneof![Just(Claude),Just(Codex),Just(Antigravity)],
        id in prop_oneof![Just(None),Just(Some("plans")),Just(Some("api")),Just(Some("other")),Just(Some("invalid"))],
        defaults in any::<bool>(),
    ){
        let mut value=declaration();
        if !defaults { value.as_object_mut().unwrap().remove("defaults"); }
        let cat=system(&value).unwrap().unwrap().catalog(true,false).unwrap();
        let decision=cat.decide(Path::new("/"),provider,id);
        if let Ok(which)=decision {
            match which {
                Decision::Folder(_) | Decision::Login => prop_assert!(false),
                Decision::Default(c) | Decision::Explicit(c) => {
                    prop_assert_eq!(provider,c.connection.source.provider());
                    if let Some(id)=id {prop_assert_eq!(id,c.connection.id.as_str())}
                }
                _=>prop_assert!(id.is_none())
            }
        }
    }
}
