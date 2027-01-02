// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn routes() -> Settings {
    Settings::from([
        ("HTTP_PROXY".into(), "http://proxy.invalid:3128".into()),
        ("https_proxy".into(), "https://[::1]:8443".into()),
        ("ALL_PROXY".into(), "socks5://127.0.0.1:1080".into()),
        (
            "no_proxy".into(),
            "localhost, .example.org,127.0.0.1,::1".into(),
        ),
    ])
}

#[test]
fn a_managed_restart_and_a_pane_without_a_shell_get_the_same_proxy_and_exclusions() {
    let home = tempfile::tempdir().unwrap();
    let empty = |_| None;
    assert!(resolve(home.path(), empty).unwrap().is_empty());
    let settings = routes();
    save(home.path(), &settings).unwrap();
    let file = home.path().join(FILE);
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    for _ in 0..2 {
        let applied = resolve(home.path(), empty).unwrap();
        assert_eq!(applied.len(), settings.len());
        for (key, value) in &settings {
            assert!(
                applied
                    .iter()
                    .any(|(k, v)| *k == key.as_str() && v == value.as_str())
            );
        }
    }
    let own = resolve(home.path(), |key| {
        (key == "http_proxy").then(|| "http://current.invalid".into())
    })
    .unwrap();
    assert_eq!(
        own,
        [("http_proxy", OsString::from("http://current.invalid"))]
    );
    let words = configure(home.path(), Action::Show).unwrap();
    assert!(words.contains("https_proxy"));
    assert!(!words.contains("invalid") && !words.contains("example.org"));
    clear(home.path()).unwrap();
    clear(home.path()).unwrap();
    assert!(resolve(home.path(), empty).unwrap().is_empty());
}

#[test]
fn one_invalid_value_refuses_the_entire_update_without_disclosing_it() {
    let home = tempfile::tempdir().unwrap();
    save(home.path(), &routes()).unwrap();
    for value in [
        "http://person:private@proxy.invalid",
        "http://one?secret",
        "http://one/a",
        "https://host:0",
        "https://host:65536",
        "http://one\nPATH=bad",
        "file:///path",
        "http://one%40two",
        "https://",
        "https://example.org:44:1",
        "http://123:bad",
    ] {
        let mut bad = routes();
        bad.insert("HTTP_PROXY".into(), value.into());
        let error = save(home.path(), &bad).unwrap_err();
        assert!(!error.contains(value) && !error.contains("private@"));
    }
    for key in ["PATH", "Proxy", "VAPOR_TASK_ID", "http_proxy "] {
        let mut bad = routes();
        bad.insert(key.into(), "http://proxy.invalid".into());
        assert!(save(home.path(), &bad).is_err());
    }
    assert_eq!(read(home.path()).unwrap(), routes());
}

#[test]
fn reject_unsafe_saved_settings_and_never_follow_a_link_to_another_file() {
    let home = tempfile::tempdir().unwrap();
    let other = home.path().join("other");
    fs::write(&other, "original").unwrap();
    let file = home.path().join(FILE);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    symlink(&other, &file).unwrap();
    assert!(read(home.path()).is_err());
    assert!(save(home.path(), &routes()).is_err());
    assert!(clear(home.path()).is_err());
    assert_eq!(fs::read_to_string(&other).unwrap(), "original");
    fs::remove_file(&file).unwrap();
    save(home.path(), &routes()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(resolve(home.path(), |_| None).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    for bad in [r#"{"PATH":"http://x"}"#, r#"{"no_proxy":"local"}"#, "{"] {
        fs::write(&file, bad).unwrap();
        assert!(resolve(home.path(), |_| None).is_err());
    }
    clear(home.path()).unwrap();
    assert!(!file.exists());
}

#[test]
fn direct_and_exclusion_overrides_do_not_mix_two_sources() {
    let home = tempfile::tempdir().unwrap();
    save(home.path(), &routes()).unwrap();
    let inherited = resolve(home.path(), |name| {
        (name == "NO_PROXY").then(|| "example.invalid".into())
    })
    .unwrap();
    assert!(
        inherited
            .iter()
            .any(|(name, value)| *name == "NO_PROXY" && value == "example.invalid")
    );
    assert!(!inherited.iter().any(|(name, _)| *name == "no_proxy"));
    assert!(inherited.iter().any(|(name, _)| *name == "HTTP_PROXY"));
    let off = resolve(home.path(), |name| {
        (name == "HTTPS_PROXY").then(OsString::new)
    })
    .unwrap();
    assert_eq!(off, [("HTTPS_PROXY", OsString::new())]);
}

#[test]
fn a_linked_config_without_a_saved_route_keeps_the_default_but_refuses_a_write() {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    symlink(other.path(), home.path().join(".config")).unwrap();
    assert!(resolve(home.path(), |_| None).unwrap().is_empty());
    assert!(save(home.path(), &routes()).is_err());
    assert!(fs::read_dir(other.path()).unwrap().next().is_none());
}

// [usage.actions]
#[test]
fn an_edit_between_open_and_validation_rechecks_the_current_route() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let other = Settings::from([("http_proxy".into(), "https://next.invalid:443".into())]);
    for clear_instead in [false, true] {
        save(home, &routes()).unwrap();
        let mut attempts = 0;
        let result = open_with(home, || {
            attempts += 1;
            let file = private_file::open_regular_below(home, Path::new(FILE))?;
            if attempts == 1 {
                if clear_instead {
                    clear(home).unwrap();
                } else {
                    save(home, &other).unwrap();
                }
            }
            Ok(file)
        })
        .expect("A concurrent edit is not an unreadable setting");
        if clear_instead {
            assert!(result.is_none());
        } else {
            let current: Settings = serde_json::from_reader(result.unwrap()).unwrap();
            assert_eq!(current, other);
        }
    }
}

// [usage.actions]
#[test]
fn no_infinite_retries_or_unchecked_replacements() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path = home.join(FILE);
    save(home, &routes()).unwrap();
    let mut attempts = 0;
    let result = open_with(home, || {
        attempts += 1;
        assert!(attempts <= OPEN_ATTEMPTS);
        let file = private_file::open_regular_below(home, Path::new(FILE))?;
        save(home, &routes()).unwrap();
        Ok(file)
    });
    assert_eq!(attempts, OPEN_ATTEMPTS);
    assert!(result.unwrap_err().contains("changed repeatedly"));

    let mut attempts = 0;
    let result = open_with(home, || {
        attempts += 1;
        let file = private_file::open_regular_below(home, Path::new(FILE))?;
        if attempts == 1 {
            save(home, &routes()).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        Ok(file)
    });
    assert_eq!(attempts, 2);
    assert_eq!(result.unwrap_err(), UNREADABLE);
}

#[test]
fn refuse_oversized_or_multiply_linked_files() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(FILE);
    save(home.path(), &routes()).unwrap();
    let copy = home.path().join("another");
    fs::hard_link(&file, &copy).unwrap();
    assert!(read(home.path()).is_err());
    fs::remove_file(copy).unwrap();
    fs::write(&file, vec![b' '; LIMIT as usize + 1]).unwrap();
    assert!(read(home.path()).is_err());
    clear(home.path()).unwrap();
}

proptest::proptest! {
    #[test]
    fn endpoints_accept_safe_hosts_and_ports_but_never_user_info(
        scheme in "(http|https|socks5|socks5h)",
        host in "[a-zA-Z0-9]{1,63}",
        n in 1u16..=u16::MAX,
        suffix in "(@|/path|#|%|\\?|\\\\|\\r|\\n)[a-z]{0,12}",
    ) {
        let good = format!("{scheme}://{host}.example:{n}");
        proptest::prop_assert!(endpoint(&good));
        let bad = format!("{good}{suffix}");
        proptest::prop_assert!(!endpoint(&bad));
    }
}

#[test]
fn observers_receive_a_whole_credential_free_route_or_nothing() {
    use std::os::unix::ffi::OsStringExt;
    assert!(for_observer(vec![]).unwrap().is_empty());
    let excluded = ("no_proxy", OsString::from("*.example.com,localhost"));
    let route = ("HTTPS_PROXY", OsString::from("http://proxy.invalid:8123"));
    assert_eq!(for_observer(vec![excluded.clone()]).unwrap().len(), 1);
    assert_eq!(
        for_observer(vec![route.clone(), excluded]).unwrap().len(),
        2
    );
    for unsafe_value in [
        (
            "ALL_PROXY",
            OsString::from("https://user:password@proxy.invalid"),
        ),
        ("HTTP_PROXY", OsString::from("http://proxy.invalid/auth")),
        ("no_proxy", OsString::from("localhost\nPATH=x")),
        ("no_proxy", OsString::from_vec(vec![255])),
        ("API_KEY", OsString::from("http://proxy.invalid")),
    ] {
        assert_eq!(
            for_observer(vec![route.clone(), unsafe_value]),
            Err(INVALID)
        );
    }
}
