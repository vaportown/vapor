// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use serde_json::json;
use tempfile::tempdir;
use vapor_proto::ProviderKind::{Claude, Codex};

fn codex(id: &str) -> Connection {
    serde_json::from_value(json!({
        "id": id, "source": "codex-api", "model": "chosen-model",
        "payer": "Accounts team", "credential_env": "TEAM_KEY"
    }))
    .unwrap()
}

fn change(home: &Path, edit: Edit) -> Result<Option<Selection>, String> {
    edit_with(home, edit, || Ok(None))
}

fn bind(home: &Path, id: &str, path: &Path) -> Selection {
    change(
        home,
        Edit::Bind {
            id: id.into(),
            path: path.into(),
        },
    )
    .unwrap()
    .unwrap()
}

// [usage.actions]
#[test]
fn a_fresh_home_needs_no_login_and_an_open_reader_sees_the_previous_complete_file() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    assert!(effective(home, None).unwrap().connections.is_empty());
    assert!(!home.join(".config").exists());

    let added = change(home, Edit::Add(codex("work"))).unwrap().unwrap();
    assert_eq!(added.payer, "Accounts team");
    assert_eq!(added.revision.len(), 64);
    let path = home.join(".config").join(FILE);
    let mut reader = private_file::open_regular(&path).unwrap();
    assert!(private_file::owned_private_regular(&reader).unwrap());
    let select_work = || {
        effective(home, None)
            .unwrap()
            .select(home, Codex, Some("work"))
            .unwrap()
            .unwrap()
            .selection()
    };
    assert_eq!(select_work(), added);
    assert!(
        effective(home, None)
            .unwrap()
            .select(home, Codex, None)
            .unwrap()
            .is_none()
    );

    let before = fs::read(&path).unwrap();
    for id in ["work", "Work", "../other", "--help"] {
        assert!(change(home, Edit::Add(codex(id))).is_err());
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    change(home, Edit::Add(codex("other"))).unwrap();
    assert_eq!(select_work(), added);
    let mut previous = Vec::new();
    reader.read_to_end(&mut previous).unwrap();
    assert_eq!(previous, before);
    assert_ne!(fs::read(&path).unwrap(), before);
    assert!(!home.join(".config/vapor/connections").exists());
}

// [usage.actions]
#[test]
fn invalid_fields_are_rejected_on_load_and_edit_without_echoing_the_input() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let file = home.join(".config").join(FILE);
    private_file::create_dir(file.parent().unwrap(), true).unwrap();
    for (field, bad) in [
        ("id", "bad\nexample"),
        ("payer", "sk-example-paste"),
        ("profile", "../example"),
        ("model", "--example"),
        ("credential_env", "example=bad"),
        ("credential_env", "VAPOR_EXAMPLE"),
        ("endpoint", "https://example.invalid"),
        ("project", "$(example)"),
        ("provider", "../example"),
    ] {
        let mut wire = json!(codex("work"));
        wire[field] = json!(bad);
        let value: Connection = serde_json::from_value(wire.clone()).unwrap();
        let why = change(home, Edit::Add(value)).unwrap_err();
        assert!(!why.contains(bad));
        assert!(!file.exists());
        let config = json!({"version": 1, "connections": [wire]});
        fs::write(&file, config.to_string()).unwrap();
        let why = effective(home, None).err().unwrap();
        assert!(!why.contains(bad));
        fs::remove_file(&file).unwrap();
    }
    for input in [
        r#"{"version":1,"connections":[],"api_key":"synthetic-input"}"#,
        r#"{"version":1,"connections":[{"id":"synthetic-input","command":"anything"}]}"#,
        r#"{"version":1,"version":1,"connections":[]}"#,
        r#"{"version":2,"connections":[]}"#,
        r#"{"version":1,"connections":["#,
    ] {
        fs::write(&file, input).unwrap();
        let why = change(home, Edit::Add(codex("work"))).unwrap_err();
        assert!(!why.contains("synthetic-input"));
        assert_eq!(fs::read_to_string(&file).unwrap(), input);
    }
    fs::write(&file, vec![b' '; MAX_BYTES + 1]).unwrap();
    assert!(effective(home, None).is_err());
    let moved = file.with_extension("saved");
    fs::rename(&file, &moved).unwrap();
    fs::write(&moved, r#"{"version":1,"connections":[]}"#).unwrap();
    private_file::link(&moved, &file).unwrap();
    assert!(effective(home, None).is_err());
    assert!(change(home, Edit::Add(codex("work"))).is_err());
    assert!(file.is_symlink());
}

// [usage.actions] [prompt.choice]
#[test]
fn managed_policy_replaces_all_personal_choices_and_can_interrupt_a_pending_edit() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let local = change(home, Edit::Add(codex("work"))).unwrap().unwrap();
    let path = home.join(".config").join(FILE);
    let before = fs::read(&path).unwrap();
    let managed = || Config {
        version: 1,
        connections: vec![codex("work")],
        projects: vec![Project {
            path: home.canonicalize().unwrap(),
            connection: "work".into(),
            revision: None,
            folder_key: None,
        }],
        ..Config::default()
    };
    let admin = effective(home, Some(managed())).unwrap();
    assert!(admin.policy.managed);
    let selected = admin.select(home, Codex, None).unwrap().unwrap();
    assert_ne!(selected.revision, local.revision);
    let mut broken = managed();
    broken.connections.clear();
    assert!(effective(home, Some(broken)).is_err());

    let interrupted = std::cell::Cell::new(false);
    let add = || Edit::Add(codex("extra"));
    assert!(edit_with(home, add(), || Ok(interrupted.replace(true).then(managed))).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(edit_with(home, add(), || Ok(Some(managed()))).is_err());
    assert!(edit_with(home, add(), || Err("unreadable policy".into())).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);

    fs::write(&path, "broken personal file").unwrap();
    assert!(effective(home, Some(managed())).is_ok());
}

fn managed_projects(paths: &[(&Path, &str)]) -> Config {
    Config {
        version: 1,
        connections: vec![codex("office"), codex("remote")],
        projects: paths
            .iter()
            .map(|&(path, connection)| Project {
                path: path.into(),
                connection: connection.into(),
                revision: None,
                folder_key: None,
            })
            .collect(),
        ..Config::default()
    }
}

// [prompt.choice]
#[test]
fn an_offline_managed_mount_keeps_its_binding_and_other_projects_work() {
    let temp = tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let mount = home.join("mount/remote");
    let office = home.join("office");
    let local = home.join("personal");
    fs::create_dir(&office).unwrap();
    fs::create_dir(&local).unwrap();
    let read = || {
        let config = managed_projects(&[(&mount, "remote"), (&office, "office")]);
        effective(&home, Some(config)).unwrap()
    };
    let offline = read();
    assert_eq!(offline.connections.len(), 2);
    assert_eq!(offline.projects[&mount], "remote");
    assert_eq!(
        project_id(&offline.projects, &office).unwrap(),
        Some("office")
    );
    assert!(read().select(&office, Codex, Some("remote")).is_err());
    assert!(read().select(&local, Codex, None).unwrap().is_none());
    assert!(read().select(&mount, Codex, None).is_err());

    let child = mount.join("src");
    fs::create_dir_all(&child).unwrap();
    let alias = home.join("shortcut");
    private_file::link(&child, &alias).unwrap();
    assert_eq!(
        project_id(&offline.projects, &alias).unwrap(),
        Some("remote")
    );
    for path in [&mount, &child, &alias] {
        let bound = read().select(path, Codex, None).unwrap().unwrap();
        assert_eq!(bound.connection.id, "remote");
        assert!(read().select(path, Codex, Some("office")).is_err());
    }

    // A redirect created after the catalog was read cannot turn a bound
    // project into an ordinary launch in the target folder.
    fs::rename(&mount, home.join("original")).unwrap();
    private_file::link(&local, &mount).unwrap();
    assert!(offline.select(&mount, Codex, None).is_err());
}

// [prompt.choice]
#[test]
fn managed_paths_must_be_canonical_and_pins_must_match_even_offline() {
    let temp = tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let missing = home.join("missing");
    let file = home.join("file");
    fs::write(&file, "").unwrap();
    let alias = home.join("alias");
    let dangling = home.join("dangling");
    private_file::link(&home, &alias).unwrap();
    private_file::link(&missing, &dangling).unwrap();
    let refused = |config| {
        let why = effective(&home, Some(config)).err().unwrap();
        assert!(
            why.contains("administrator") && !why.contains("unbind"),
            "{why}"
        );
    };
    for path in [
        PathBuf::from("relative"),
        home.join("missing/../other"),
        home.join("missing/./other"),
        home.join("missing//other"),
        home.join("missing/"),
        file,
        alias.join("missing"),
        alias,
        dangling,
    ] {
        refused(managed_projects(&[(&path, "office")]));
    }
    let mut pinned = managed_projects(&[(&missing, "office")]);
    pinned.projects[0].folder_key = crate::trail::profile_key(&home);
    refused(pinned);
    let mut changed = managed_projects(&[(&missing, "office")]);
    changed.projects[0].revision = Some("changed".into());
    refused(changed);
    refused(managed_projects(&[(&missing, "unknown")]));
}

// [prompt.choice]
#[test]
fn the_closest_physical_folder_wins_and_never_permits_a_different_client_or_id() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let root = home.join("office");
    let inner = root.join("payments");
    let leaf = inner.join("src");
    let alias = home.join("shortcut");
    let adjacent = home.join("office-old");
    fs::create_dir_all(&leaf).unwrap();
    fs::create_dir(&adjacent).unwrap();
    private_file::link(&inner, &alias).unwrap();
    for id in ["office", "payments"] {
        change(home, Edit::Add(codex(id))).unwrap();
    }
    let outer = bind(home, "office", &root);
    let nested = bind(home, "payments", &alias);
    let pick = |cwd: &Path, provider, id| effective(home, None).unwrap().select(cwd, provider, id);
    assert_eq!(
        pick(&root, Codex, None).unwrap().unwrap().selection(),
        outer
    );
    for folder in [&leaf, &inner, &alias] {
        assert_eq!(
            pick(folder, Codex, None).unwrap().unwrap().selection(),
            nested
        );
        for result in [
            pick(folder, Codex, Some("office")),
            pick(folder, Claude, None),
        ] {
            assert!(result.unwrap_err().contains("vapor connections here"));
        }
    }
    assert!(pick(&adjacent, Codex, None).unwrap().is_none());
    assert!(pick(&adjacent, Codex, Some("missing")).is_err());
    assert!(pick(&home.join("missing"), Codex, None).is_err());
    assert!(
        change(
            home,
            Edit::Bind {
                id: "office".into(),
                path: inner.clone()
            }
        )
        .is_err()
    );
    assert!(change(home, Edit::Unbind(leaf.clone())).is_err());
    assert!(change(home, Edit::Remove("payments".into())).is_err());
    change(home, Edit::Unbind(alias)).unwrap();
    assert_eq!(
        pick(&leaf, Codex, None).unwrap().unwrap().selection(),
        outer
    );
    change(home, Edit::Remove("payments".into())).unwrap();
    assert_eq!(effective(home, None).unwrap().connections.len(), 1);
}

// [prompt.choice]
#[test]
fn a_changed_payer_needs_a_new_binding_and_a_missing_folder_can_be_unbound() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let path = home.join(".config").join(FILE);
    let folder = home.join("office");
    fs::create_dir(&folder).unwrap();
    change(home, Edit::Add(codex("work"))).unwrap();
    let first = bind(home, "work", &folder);
    let mut config = personal(home).unwrap();
    config.connections[0].payer = "Second team".into();
    fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(effective(home, None).is_err());
    change(home, Edit::Unbind(folder.clone())).unwrap();
    let next = bind(home, "work", &folder);
    assert_ne!(next.revision, first.revision);
    assert_eq!(next.payer, "Second team");
    fs::rename(&folder, home.join("moved")).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(effective(home, None).is_err());
    let alias = home.join("alias");
    private_file::link(home, &alias).unwrap();
    fs::remove_dir(&folder).unwrap();
    assert!(effective(home, None).is_err());
    change(home, Edit::Unbind(alias.join("office"))).unwrap();
    assert!(effective(home, None).unwrap().projects.is_empty());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    // [usage.actions]
    #[test]
    fn profiles_never_interpret_paths_and_a_changed_reference_invalidates_the_revision(
        profile in prop_oneof!["[a-z][a-z0-9.-]{0,32}", ".{0,80}"]
    ) {
        let mut c = codex("work");
        c.profile = Some(profile.clone());
        if validate_fields(&c).is_ok() {
            prop_assert!(profile.len() <= 64);
            prop_assert_eq!(Path::new(&profile).components().count(), 1);
            prop_assert!(Path::new(&profile).file_name().is_some());
            let original = revision(&c, false).unwrap();
            let bytes = serde_json::to_vec_pretty(&c).unwrap();
            let again: Connection = serde_json::from_slice(&bytes).unwrap();
            prop_assert_eq!(&revision(&again, false).unwrap(), &original);
            c.credential_env = Some("OTHER_KEY".into());
            prop_assert_ne!(revision(&c, false).unwrap(), original);
        }
    }
}

// [prompt.default] Another terminal can switch the payer during confirmation.
#[test]
fn a_stale_confirmation_never_changes_the_payer_or_the_saved_model() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let a = change(home, Edit::Add(codex("first"))).unwrap().unwrap();
    let b = change(home, Edit::Add(codex("second"))).unwrap().unwrap();
    review_default(home, Codex, None, Some(&a), |_| Ok(())).unwrap();
    let initial = effective(home, None).unwrap().policy.defaults[&Codex].clone();
    review_default(home, Codex, Some(&initial), Some(&b), |_| Ok(())).unwrap();
    let path = home.join(".config").join(FILE);
    let before = fs::read(&path).unwrap();
    for expected in [None, Some(&initial)] {
        assert!(
            review_default(home, Codex, expected, None, |_| panic!("wrote stale model")).is_err()
        );
    }
    let latest = effective(home, None).unwrap().policy.defaults[&Codex].clone();
    assert!(
        review_default(home, Codex, Some(&latest), None, |_| Err(
            "interrupted".into()
        ))
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    review_default(home, Codex, Some(&latest), None, |_| Ok(())).unwrap();
    assert!(effective(home, None).unwrap().policy.defaults.is_empty());
}
