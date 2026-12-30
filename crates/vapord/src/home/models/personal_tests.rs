// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use std::fs;
use vapor_proto::home::DefaultEdit;
use vapor_providers::defaults;

// [prompt.default] Migration is a one-time copy, including when a previous
// process stopped after the config write but before retiring the old fields.
#[tokio::test]
async fn importing_a_saved_choice_keeps_explicit_toml_history_and_future_deletions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = DaemonState::new(Default::default(), Some(home.join("pool.json")), None)
        .with_home_dir(home.to_owned());
    let config = home.join(".config/vapor/config.toml");
    let settings = home.join(vapor_proto::settings::Saved::FILE);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(settings, r#"{"model-quality":"balanced"}"#).unwrap();
    let legacy = Choice {
        target: Target::Model(Family::Sol),
        effort: Some(Effort::High),
        ultra: false,
        ..Home::empty().choices.default
    };
    change(&state, |old| {
        old.chosen = true;
        // Populate the file exactly as the older screen did, including the
        // unselected placeholder Opus Max it copied on the first Codex save.
        old.choices.default = Home::empty().choices.default;
        old.choices.default.target = Target::Model(Family::Opus);
        choice::make_default(&mut old.choices, &legacy);
        assert!(old.choices.efforts.contains(&(Family::Opus, Effort::Max)));
        choice::remember(&mut old.choices, &legacy);
    })
    .unwrap();
    let old = fs::read(file(&state).unwrap()).unwrap();
    fs::write(&config, "[defaults]\nclaude = 'fable'\nhome = 'claude'\n").unwrap();
    import(&state).unwrap();
    let start = defaults::read(home).unwrap().unwrap();
    assert_eq!(start.home, Some(Client::Claude));
    assert!(start.models.contains(&Family::Fable));
    assert!(start.models.contains(&Family::Sol));
    assert_eq!(start.efforts, [(Family::Sol, Effort::High)]);
    assert_eq!(start.quality, Some(Quality::Balanced));
    let before = fs::read(&config).unwrap();
    fs::write(file(&state).unwrap(), old).unwrap();
    import(&state).unwrap();
    assert_eq!(fs::read(&config).unwrap(), before);
    assert_eq!(saved(&state).choices.recent, [legacy]);
    assert!(saved(&state).choices.models.is_empty());
    fs::write(&config, "[defaults]\n").unwrap();
    import(&state).unwrap();
    assert_eq!(choices(&state).quality, Quality::Best);
    assert!(choices(&state).models.is_empty());
    fs::write(&config, "[update]\n").unwrap();
    import(&state).unwrap();
    assert_eq!(choices(&state).quality, Quality::Best);
    assert!(choices(&state).models.is_empty());
    let mission = Choice {
        target: Target::Mission,
        effort: None,
        ..Home::empty().choices.default
    };
    set_default(&state, mission.clone()).await.unwrap();
    import(&state).unwrap();
    assert_eq!(choices(&state).default, mission);
    change_default(&state, String::new(), DefaultEdit::Home { client: None })
        .await
        .unwrap();
    assert_eq!(choices(&state).default.target, Target::Model(Family::Astra));
}

// [settings.now] Never erase old choices if migration is interrupted.
#[test]
fn broken_toml_stops_import_and_retries_without_disclosing_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = DaemonState::new(Default::default(), Some(home.join("pool.json")), None)
        .with_home_dir(home.to_owned());
    import(&state).unwrap();
    assert!(!home.join(".config").exists());
    let config = home.join(".config/vapor/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let bad = "[defaults]\ncodex='example-private-value\n";
    fs::write(&config, bad).unwrap();
    change(&state, |old| old.choices.models.push(Family::Sonnet)).unwrap();
    let old = fs::read(file(&state).unwrap()).unwrap();
    assert!(
        !import(&state)
            .unwrap_err()
            .contains("example-private-value")
    );
    assert_eq!(fs::read(file(&state).unwrap()).unwrap(), old);
    assert_eq!(fs::read_to_string(&config).unwrap(), bad);
    // A typo in one client cannot change the others during an upgrade.
    fs::write(&config, "[defaults]\ncodex='sonnet'\n").unwrap();
    assert!(import(&state).is_err());
    assert_eq!(preferences(&state).models, [Family::Sonnet]);
    assert!(preferences(&state).problems.contains_key(&Client::Codex));
    assert_eq!(fs::read(file(&state).unwrap()).unwrap(), old);
    fs::write(&config, "[update]\n").unwrap();
    import(&state).unwrap();
    assert_eq!(
        defaults::read(home).unwrap().unwrap().models,
        [Family::Sonnet]
    );
}

// [prompt.default] An older Ultra switch never displaces a level set by hand.
#[test]
fn explicit_effort_in_the_file_has_priority_during_import() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = DaemonState::new(Default::default(), Some(home.join("pool.json")), None)
        .with_home_dir(home.to_owned());
    let config = home.join(".config/vapor/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        "[defaults]\nultra=['astra']\n[defaults.efforts]\nopus='low'\n",
    )
    .unwrap();
    change(&state, |old| {
        old.chosen = true;
        old.choices.default.target = Target::Model(Family::Opus);
        old.choices.default.ultra = true;
        old.choices
            .efforts
            .push((Family::Astra, Effort::Persistent));
    })
    .unwrap();
    import(&state).unwrap();
    let p = preferences(&state);
    assert_eq!(p.efforts, [(Family::Opus, Effort::Low)]);
    assert_eq!(p.ultra, [Family::Astra]);
    assert_eq!(p.home, Some(Client::Claude));
}
