// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::private_file::{
    Create, create_dir, hold_private_dir, lock, open, open_regular, open_regular_below,
    owned_private_regular,
};
use std::fs::{self, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn system_tool(dir: &Path, name: &str, args: &[&str]) {
    let executable = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join(name);
    let mut child = Command::new(executable)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "{name} failed with {status}");
            return;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} timeout");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn files_are_private_from_creation_and_a_second_opener_cannot_replace_them() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("nested/data");
    create_dir(&data, true).unwrap();
    create_dir(&data, true).unwrap();
    assert_eq!(
        create_dir(&data, false).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let path = data.join("owner");
    let mut owner = open(&path, Create::New).unwrap();
    assert!(owned_private_regular(&owner).unwrap());
    owner.write_all(b"abc").unwrap();
    assert_eq!(
        open(&path, Create::New).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    for text in [b"d", b"e"] {
        open(&path, Create::Append)
            .unwrap()
            .write_all(text)
            .unwrap();
    }
    assert!(fs::rename(&path, data.join("moved")).is_err());
    let mut copy = String::new();
    open_regular_below(base.path(), Path::new("nested/data/owner"))
        .unwrap()
        .read_to_string(&mut copy)
        .unwrap();
    assert_eq!(copy, "abcde");
    drop(owner);
    let alias = data.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(!owned_private_regular(&open_regular(&path).unwrap()).unwrap());
    assert!(open(&alias, Create::OpenOrCreate).is_err());
    assert!(open(&path, Create::Append).is_err());
    assert_eq!(fs::read(&alias).unwrap(), b"abcde");
}

#[test]
fn a_private_lock_remains_exclusive_across_opens_and_releases_on_drop() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join("writer.lock");
    let owner = lock(&path).unwrap();
    let contender = open(&path, Create::OpenOrCreate).unwrap();
    assert!(matches!(
        contender.try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    drop(owner);
    contender.try_lock().unwrap();
    drop(contender);
    let reopened = lock(&path).unwrap();
    assert!(owned_private_regular(&reopened).unwrap());
}

#[test]
fn new_permissions_are_checked_on_the_live_handle_and_never_silently_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test-file");
    let mut file = open(&path, Create::New).unwrap();
    file.write_all(b"fixture").unwrap();
    assert!(owned_private_regular(&file).unwrap());
    system_tool(
        dir.path(),
        "icacls.exe",
        &["test-file", "/grant", "*S-1-1-0:(R)"],
    );
    assert!(!owned_private_regular(&file).unwrap());
    drop(file);
    assert!(open(&path, Create::OpenOrCreate).is_err());
    assert!(open(&path, Create::Append).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"fixture");
    assert!(!owned_private_regular(&open_regular(&path).unwrap()).unwrap());
}

#[test]
fn private_paths_reject_device_names_streams_and_junctions_before_io() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("data");
    create_dir(&data, false).unwrap();
    let hold = hold_private_dir(&data, false).unwrap();
    assert!(fs::rename(&data, base.path().join("moved")).is_err());
    drop(hold);
    fs::rename(&data, base.path().join("moved")).unwrap();
    system_tool(
        base.path(),
        "cmd.exe",
        &["/d", "/c", "mklink", "/J", "alias", "moved"],
    );
    let alias = base.path().join("alias");
    assert!(hold_private_dir(&alias, false).is_err());
    assert!(create_dir(&alias.join("folder"), true).is_err());
    assert!(open(&alias.join("stamp"), Create::New).is_err());
    assert_eq!(fs::read_dir(base.path().join("moved")).unwrap().count(), 0);
    let path = base.path().join("moved/stamp");
    drop(open(&path, Create::New).unwrap());
    for candidate in [
        r"alias\stamp",
        r"moved\..\moved\stamp",
        r"moved\stamp:alternate",
        r"moved\stamp.",
        r"moved\stamp ",
        r"moved\CON.txt",
        r"moved\LPT1",
    ] {
        assert!(
            open_regular_below(base.path(), Path::new(candidate)).is_err(),
            "{candidate}"
        );
    }
    assert!(open_regular_below(&alias, &path).is_err());
    assert!(super::local_path(Path::new(r"\\example.invalid\share\entry")).is_err());
    fs::remove_dir(alias).unwrap();
}

#[test]
fn mixed_separators_and_verbatim_disk_paths_address_one_private_file_past_max_path() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let component = "nested".repeat(15);
    let mixed = base
        .path()
        .join(format!(r"{component}\{component}/{component}"));
    let verbatim = root.join(&component).join(&component).join(&component);
    assert!(mixed.as_os_str().len() > 260);
    create_dir(&mixed, true).unwrap();
    let _held = hold_private_dir(&verbatim, false).unwrap();
    let mut file = open(&verbatim.join("sample"), Create::New).unwrap();
    file.write_all(b"proof").unwrap();
    let mut read = String::new();
    open_regular(&mixed.join("sample"))
        .unwrap()
        .read_to_string(&mut read)
        .unwrap();
    assert_eq!(read, "proof");
}

#[test]
fn profiles_hold_the_active_database_and_lock_both_locations_until_close() {
    use crate::private_file::profile;
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let custom = home.path().join("custom/state.json");
    let first = profile::acquire(home.path(), Some(&custom)).unwrap();
    assert!(first.requires_local_token());
    assert!(profile::acquire(home.path(), None).is_err());
    assert!(profile::acquire(other.path(), Some(&custom)).is_err());
    let data = custom.parent().unwrap();
    assert!(fs::rename(data, home.path().join("archive")).is_err());
    for name in ["vapor.db", "vapor.db.session-views"] {
        let path = data.join(name);
        assert!(owned_private_regular(&open_regular(&path).unwrap()).unwrap());
        assert!(fs::rename(&path, data.join("moved")).is_err());
    }
    drop(first);
    // A host that stops without closing SQLite leaves journals that SQLite
    // created itself. They carry only the entry inherited from the private folder.
    for name in ["vapor.db-wal", "vapor.db-shm"] {
        let side = data.join(name);
        fs::write(&side, b"").unwrap();
        assert!(owned_private_regular(&open_regular(&side).unwrap()).unwrap());
    }
    let acquired_again = profile::acquire(home.path(), Some(&custom)).unwrap();
    drop(acquired_again);
    let open_folder = home.path().join("vapor.db-wal");
    fs::write(&open_folder, b"").unwrap();
    assert!(!owned_private_regular(&open_regular(&open_folder).unwrap()).unwrap());
    assert!(profile::acquire(home.path(), Some(Path::new("pool.json"))).is_err());
}

#[test]
fn a_profile_cannot_adopt_detached_journals_or_a_foreign_witness() {
    use crate::private_file::profile;
    for name in [
        "vapor.db-wal",
        "vapor.db.session-views",
        "vapor.db.session-views-shm",
    ] {
        let home = tempfile::tempdir().unwrap();
        let db = crate::paths::default_vapor_db_path(home.path());
        create_dir(db.parent().unwrap(), true).unwrap();
        let side = db.with_file_name(name);
        open(&side, Create::New)
            .unwrap()
            .write_all(b"other")
            .unwrap();
        assert!(profile::acquire(home.path(), None).is_err());
        assert!(!db.exists());
        assert_eq!(fs::read(&side).unwrap(), b"other");
    }
}

#[test]
fn a_local_token_must_be_whole_and_private_throughout_restart() {
    use crate::private_file::profile;
    use std::io::Seek;
    let home = tempfile::tempdir().unwrap();
    let token = crate::paths::default_vapor_db_path(home.path()).with_file_name("local-token");
    let owner = profile::acquire(home.path(), None).unwrap();
    let value = b"0123456789abcdef".repeat(4);
    let mut output = open(&token, Create::New).unwrap();
    for n in [0, 63, 64, 65, 64] {
        output.set_len(0).unwrap();
        output.rewind().unwrap();
        output.write_all(&value[..n.min(64)]).unwrap();
        if n > 64 {
            output.write_all(b"0").unwrap();
        }
        assert_eq!(profile::read_token(&token).is_ok(), n == 64);
    }
    drop(output);
    drop(owner);
    system_tool(
        token.parent().unwrap(),
        "icacls.exe",
        &["local-token", "/grant", "*S-1-1-0:(R)"],
    );
    assert_eq!(fs::read(&token).unwrap(), value);
    assert!(profile::read_token(&token).is_err());
    assert!(profile::acquire(home.path(), None).is_err());
    assert!(profile::hold_parent_for_write(&token).is_err());
}
