// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;
use std::fs;
use tempfile::tempdir;
use vapor_proto::home::Family::*;

fn fixture(text: &str) -> (tempfile::TempDir, PathBuf) {
    let home = tempdir().unwrap();
    let path = home.path().join(".config/vapor/config.toml");
    private_file::create_dir(path.parent().unwrap(), true).unwrap();
    fs::write(&path, text).unwrap();
    (home, path)
}

fn saved(home: &Path) -> Personal {
    read(home).unwrap().unwrap()
}

// [prompt.default]
#[test]
fn the_order_accepts_each_subscription_once_and_never_a_metered_client() {
    for order in [
        "['codex', 'agy', 'claude']",
        "['agy', 'claude', 'codex']",
        "['grok', 'claude', 'agy', 'codex']",
    ] {
        let (home, path) = fixture(&format!("[defaults]\norder = {order} # keep\n"));
        let mut prefs = saved(home.path());
        assert!(prefs.error.is_none(), "{:?}", prefs.error);
        prefs.models.push(Astra);
        save(home.path(), &prefs, Some(&prefs.revision)).unwrap();
        assert!(
            fs::read_to_string(path)
                .unwrap()
                .contains(&format!("order = {order} # keep"))
        );
    }
    for order in [
        "'codex'",
        "['codex', 'claude']",
        "['codex', 'agy', 'codex']",
        "['codex', 'claude', 'opencode']",
        "['codex', 'claude', 'agy', 'openrouter']",
        "['codex', 'claude', 1]",
    ] {
        let (home, _) = fixture(&format!("[defaults]\norder = {order}\n"));
        assert!(saved(home.path()).error.is_some(), "{order}");
    }
}

// [prompt.default]
#[test]
fn each_login_client_keeps_its_own_family() {
    let home = tempdir().unwrap();
    assert_eq!(read(home.path()).unwrap(), None);
    assert!(!home.path().join(".config").exists());
    for models in [
        vec![Opus, Astra],
        vec![Sonnet, Sol],
        vec![Fable, Astra, Carbon],
        vec![Opus, Astra, Neon, Grok],
    ] {
        let expected = read(home.path()).unwrap().map(|p| p.revision);
        let prefs = Personal {
            home: Some(Client::Codex),
            models,
            efforts: vec![(Astra, Effort::Max), (AntigravityOpus, Effort::High)],
            ultra: vec![Astra],
            quality: Some(Quality::Balanced),
            ..Personal::default()
        };
        save(home.path(), &prefs, expected.as_deref()).unwrap();
        let mut current = saved(home.path());
        assert!(!std::mem::take(&mut current.revision).is_empty());
        assert_eq!(current, prefs);
    }
    let current = saved(home.path());
    save(home.path(), &Personal::default(), Some(&current.revision)).unwrap();
    let mut empty = saved(home.path());
    empty.revision.clear();
    assert_eq!(empty, Personal::default());
}

// [settings.now]
#[test]
fn edit_preserves_other_sections_comments_and_unchanged_spelling() {
    for newline in ["\n", "\r\n"] {
        let other = "[update] # settings\nmode = 'notify'\n[other]\nx = '''\n[defaults]\n'''\n";
        let original = format!(
            "{other}[defaults] # mine\n# next\nclaude='fable'\n  codex  = 'sol' # work\n\
             agy='carbon'  # keep this\n[defaults.efforts]\nsol = 'high'\n[last]\nkey = 3"
        )
        .replace('\n', newline);
        let (home, path) = fixture(&original);
        let mut prefs = saved(home.path());
        prefs.home = Some(Client::Codex);
        prefs.models = vec![Astra, Fable];
        prefs.efforts = vec![(Astra, Effort::Persistent)];
        save(home.path(), &prefs, Some(&prefs.revision)).unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with(&other.replace('\n', newline)));
        assert!(contents.ends_with(&format!("[last]{newline}key = 3")));
        assert!(contents.contains(&format!("# next{newline}claude='fable'")));
        assert!(contents.contains("# keep this"));
        assert!(contents.contains("  codex  = \"astra\" # work"));
        assert!(contents.contains(&format!("[defaults] # mine{newline}home = \"codex\"")));
        assert!(!contents.contains("sol"));
        let after = saved(home.path());
        assert_eq!(after.home, Some(Client::Codex));
        assert_eq!(after.efforts, [(Astra, Effort::Persistent)]);
        assert_eq!(after.models, [Fable, Astra]);
    }
}

#[test]
fn stale_edits_never_overwrite_an_update_or_a_deletion() {
    let (home, path) = fixture("[update]\nmode='off'");
    assert_eq!(read(home.path()).unwrap(), None);
    let start = Personal {
        models: vec![Opus],
        ..Personal::default()
    };
    save(home.path(), &start, None).unwrap();
    let revision = saved(home.path()).revision;
    let original = fs::read_to_string(&path).unwrap();
    assert!(original.starts_with("[update]\nmode='off'\n"));
    assert!(save(home.path(), &Personal::default(), None).is_err());
    let revised = original.replace("off", "notify");
    fs::write(&path, &revised).unwrap();
    assert!(save(home.path(), &Personal::default(), Some(&revision)).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), revised);
    let current = saved(home.path());
    fs::remove_file(&path).unwrap();
    assert!(save(home.path(), &start, Some(&current.revision)).is_err());
    assert!(!path.exists());
}

#[test]
fn a_wrong_model_only_blocks_its_client() {
    let (home, path) = fixture("[defaults]\ncodex = 'opus'\nagy = 'claude-opus'\nclaude = 'opus'");
    let prefs = saved(home.path());
    assert!(prefs.error.is_none());
    assert_eq!(prefs.models, [Opus, AntigravityOpus]);
    assert_eq!(prefs.problems.len(), 1);
    assert!(prefs.problems[&Client::Codex].contains("line 2"));
    let before = fs::read(&path).unwrap();
    assert!(save(home.path(), &Personal::default(), Some(&prefs.revision)).is_err());
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn errors_name_the_line_without_echoing_the_input() {
    for input in [
        "codex = 'sensitive sample'",
        "codex = 'sensitive sample",
        "home = 'sensitive sample'",
        "effort = 'sensitive sample'",
        "ultra = ['sensitive sample']",
        "ultra = ['carbon']",
        "claude = 3",
        "typo = 'sensitive sample'",
        "[defaults.efforts]\nopus = 'persistent'",
        "[defaults.efforts]\nastra = 'ultra'",
        "[defaults.efforts]\nastra = 'sensitive sample'",
    ] {
        let text = format!("[defaults]\n{input}");
        let (home, path) = fixture(&text);
        let (message, revision) = match read(home.path()) {
            Err(problem) => {
                assert!(problem.contains("update"));
                (problem, None)
            }
            Ok(Some(prefs)) => (
                prefs
                    .error
                    .or_else(|| prefs.problems.into_values().next())
                    .unwrap(),
                Some(prefs.revision),
            ),
            Ok(None) => panic!("missing error"),
        };
        assert!(message.contains("line "), "{message}");
        assert!(!message.contains("sensitive"));
        assert!(save(home.path(), &Personal::default(), revision.as_deref()).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), text);
    }
}

#[test]
fn invalid_typed_choices_and_linked_files_leave_the_original_alone() {
    let (home, path) = fixture("[defaults]\n");
    let current = saved(home.path());
    for models in [vec![Local], vec![Astra, Astra], vec![Astra, Sol]] {
        let prefs = Personal {
            models,
            ..Personal::default()
        };
        assert!(save(home.path(), &prefs, Some(&current.revision)).is_err());
        assert_eq!(saved(home.path()), current);
    }
    let other = home.path().join("other.toml");
    fs::rename(&path, &other).unwrap();
    private_file::link(&other, &path).unwrap();
    assert!(read(home.path()).is_err());
    assert!(save(home.path(), &current, None).is_err());
    assert!(path.is_symlink());
    assert_eq!(fs::read_to_string(other).unwrap(), "[defaults]\n");
}

#[test]
fn two_settings_screens_cannot_both_replace_one_revision() {
    let (home, _) = fixture("[defaults]\n");
    let before = saved(home.path());
    let outcomes = std::thread::scope(|scope| {
        let save_model = |family| {
            let mut prefs = before.clone();
            prefs.models.push(family);
            save(home.path(), &prefs, Some(&before.revision)).map(|()| family)
        };
        let first = scope.spawn(move || save_model(Opus));
        let second = scope.spawn(move || save_model(Astra));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let winners: Vec<_> = outcomes.into_iter().flatten().collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(saved(home.path()).models, winners);
}

#[test]
fn deleting_a_multiline_value_keeps_its_comments() {
    let raw = "[defaults]\nultra = [\n  'astra', # only here\n] # last\n[update]\nmode='off'";
    let prefs = personal(&parse(raw).unwrap(), raw).unwrap();
    let text = edit::apply(raw, &Personal::default(), Some(&prefs.revision)).unwrap();
    assert_eq!(
        text,
        "[defaults]\n# only here\n# last\n[update]\nmode='off'"
    );
}

#[test]
fn a_failed_write_leaves_the_old_settings_readable() {
    let (home, path) = fixture("[defaults]\ncodex='sol'\n");
    let old = saved(home.path());
    fs::create_dir(path.with_extension("lock")).unwrap();
    assert!(save(home.path(), &Personal::default(), Some(&old.revision)).is_err());
    assert_eq!(saved(home.path()), old);
}

proptest! {
    #[test]
    fn edits_only_change_the_selected_table(
        codex in prop::option::of(prop::sample::select(vec![Astra, Sol, Terra])),
        claude in prop::option::of(prop::sample::select(vec![Opus, Sonnet, Fable])),
        agy in prop::option::of(prop::sample::select(vec![Neon, Carbon, Helium, AntigravityOpus, AntigravitySonnet])),
        comment in "[a-zA-Z0-9# =]{0,24}",
    ) {
        let other = format!("[update] # {comment}\nmode='notify'\n");
        let raw = format!("{other}[defaults]\nclaude = 'sonnet'\n[defaults.efforts]\nastra='max'");
        let mut prefs = personal(&parse(&raw).unwrap(), &raw).unwrap();
        prefs.models = [claude, codex, agy].into_iter().flatten().collect();
        let edited = edit::apply(&raw, &prefs, Some(&prefs.revision)).unwrap();
        prop_assert!(edited.starts_with(&other));
        prop_assert!(edited.ends_with("[defaults.efforts]\nastra='max'"));
        let stored = personal(&parse(&edited).unwrap(), &edited).unwrap();
        prop_assert_eq!(stored.models, prefs.models);
        prop_assert_eq!(stored.efforts, prefs.efforts);
    }

    #[test]
    fn arbitrary_values_never_select_a_family_from_another_client(
        value in prop_oneof![any::<String>(), "[a-zA-Z-]{1,20}".prop_map(|s| format!("'{s}'"))],
    ) {
        let raw = format!("[defaults]\nclaude = {value}");
        if let Ok(doc) = parse(&raw)
            && let Some(prefs) = personal(&doc, &raw)
        {
            prop_assert!(prefs.models.iter().filter(|f| f.client() == Client::Claude).count() <= 1);
            if let Some(family) = prefs.models.iter().find(|f| f.client() == Client::Claude) {
                let name = doc["defaults"]["claude"].as_str().unwrap();
                prop_assert!(family.name().eq_ignore_ascii_case(name));
            }
        }
    }
}
