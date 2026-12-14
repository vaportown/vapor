// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run the shipped command against a synthetic home. Never contact a daemon.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use vapor_files::{
    FileKind, Way,
    library::{Admission, Library},
    manifest::{self, FileMeta, TrashBy},
};
use vapor_os::rusqlite::Connection;
use vapor_store::{VaporStore, default_vapor_db_path, sqlite_ffi::SqliteConn};

struct Fixture {
    root: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let data = default_vapor_db_path(&home).parent().unwrap().to_owned();
        fs::create_dir_all(&data).unwrap();
        fs::create_dir(root.path().join("keys")).unwrap();
        Self { root, home, data }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    fn store(&self) -> VaporStore {
        VaporStore::open(&self.data.join("vapor.db"), "test-device").unwrap()
    }
    fn library(&self, bytes: &[u8]) -> (Connection, FileMeta) {
        let mut db = connection(&self.data.join("vapor.db"));
        db.execute_batch(
            "CREATE TABLE file_standalone_key(singleton INTEGER PRIMARY KEY,key BLOB NOT NULL);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO file_standalone_key VALUES(1,?1)",
            [&[8u8; 32][..]],
        )
        .unwrap();
        let lib = Library::open(&self.data, &mut db, [8; 32]).unwrap();
        let entry = Admission {
            kind: FileKind::Other,
            way: Way::Imported,
            mime: "application/octet-stream",
            name: "fixture.bin",
            actor: "person",
            host: "test",
            now: 100,
            holder: None,
            signed_in_page: false,
        };
        let (meta, _) = lib
            .ingest(&mut db, bytes, entry, bytes.len() as u64)
            .unwrap();
        (db, meta)
    }
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vapor"));
        command
            .env_clear()
            .env("HOME", &self.home)
            .current_dir(self.root.path())
            .arg("backup");
        command
    }
    fn run(&self, args: &[&str], success: bool) -> String {
        let out = self.command().args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), success, "backup {args:?}: {err}");
        String::from_utf8(out.stdout).unwrap()
    }
    fn create(&self, success: bool) {
        self.run(
            &["create", "--to", "copy", "--key-file", "keys/key"],
            success,
        );
        assert_eq!(self.path("copy").exists(), success);
        assert_eq!(self.path("keys/key").exists(), success);
    }
    fn verify(&self, success: bool) {
        self.run(
            &["verify", "--from", "copy", "--key-file", "keys/key"],
            success,
        );
    }
    fn restore(&self, success: bool) {
        self.run(
            &[
                "restore",
                "--from",
                "copy",
                "--key-file",
                "keys/key",
                "--to",
                "new",
            ],
            success,
        );
        assert_eq!(self.path("new").exists(), success);
    }
}

fn connection(path: &Path) -> Connection {
    SqliteConn::open_file(path)
        .unwrap()
        .into_companion_connection()
}

fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

// spec[verify files.immutable]
#[test]
fn backup_recovers_a_live_wal_outbox_and_trash_without_the_original_host() {
    let f = Fixture::new();
    let store = f.store();
    let bytes = vec![42u8; (1 << 20) + 1];
    let (mut db, meta) = f.library(&bytes);
    manifest::trash(
        &mut db,
        &meta.id,
        TrashBy::Person {
            actor: "person",
            host: "test",
        },
        110,
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO _vapor_view_grants VALUES('grant','host','project','instance',NULL,'cursor');",
    )
    .unwrap();
    let (_, post) = store
        .forum_post("fixture", None, "note", "person", "unsent fixture", 123)
        .unwrap();
    let edits = count(&db, "_vapor_outbox");
    assert!(edits > 0);
    assert!(f.data.join("vapor.db-wal").metadata().unwrap().len() > 0);
    assert!(f.data.join("vapor.db.session-views").exists());
    f.create(true);
    assert!(
        !fs::read(f.path("copy"))
            .unwrap()
            .windows(b"unsent fixture".len())
            .any(|s| s == b"unsent fixture")
    );
    db.execute_batch("DELETE FROM _vapor_view_grants").unwrap();
    drop((db, store));
    fs::rename(&f.home, f.path("lost")).unwrap();
    f.verify(true);
    f.restore(true);
    let new = f.path("new");
    let snapshot = new.join("quarantined.sqlite");
    assert!(!new.join("vapor.db").exists());
    assert!(!new.join("quarantined.sqlite.session-views").exists());
    assert!(!f.home.exists());
    for path in [&new, &snapshot, &f.path("copy"), &f.path("keys/key")] {
        assert_eq!(
            vapor_os::private_file::is_private(&path.metadata().unwrap()),
            Some(true)
        );
    }
    // Deliberately open only this fixture to exercise the product's independent
    // witness reset. The command must never open the result as a live host.
    let recovered = VaporStore::open(&snapshot, "recovery-test").unwrap();
    assert!(recovered.forum_post_by_id(&post.id).unwrap().is_some());
    let db = connection(&snapshot);
    assert_eq!(count(&db, "_vapor_outbox"), edits);
    assert_eq!(count(&db, "_vapor_view_grants"), 0);
    let lib = Library::try_open_existing(&new, &db, [8; 32])
        .unwrap()
        .unwrap();
    let restored = manifest::get(&db, &meta.id).unwrap().unwrap();
    assert!(restored.trash.is_some());
    let mut recovered_bytes = Vec::new();
    lib.read(&restored)
        .unwrap()
        .0
        .read_to_end(&mut recovered_bytes)
        .unwrap();
    assert_eq!(recovered_bytes, bytes);
}

// spec[verify crypto.at-rest.aes256]
#[test]
fn backup_rejects_a_wrong_key_truncation_corruption_and_an_unsealed_suffix() {
    let f = Fixture::new();
    let _store = f.store(); // A host can have no file library yet.
    f.create(true);
    f.verify(true);
    let key = f.path("keys/key");
    fs::rename(&key, f.path("keys/original")).unwrap();
    f.verify(false);
    f.restore(false);
    {
        use std::io::Write;
        let mut bad =
            vapor_os::private_file::open(&key, vapor_os::private_file::Create::New).unwrap();
        bad.write_all(&[77; 32]).unwrap();
    }
    f.verify(false);
    f.restore(false);
    fs::rename(&key, f.path("keys/wrong")).unwrap();
    fs::rename(f.path("keys/original"), &key).unwrap();
    let copy = f.path("copy");
    let archive = fs::read(&copy).unwrap();
    let mut changed = archive.clone();
    changed[archive.len() / 2] ^= 1;
    let mut extra = archive.clone();
    extra.push(1);
    for bad in [changed, extra, archive[..archive.len() - 1].to_vec()] {
        fs::write(&copy, bad).unwrap();
        f.verify(false);
        f.restore(false);
    }
    fs::write(&copy, archive).unwrap();
    f.restore(true);
    assert!(!f.path("new/files").exists());
}

#[test]
fn backup_leaves_a_missing_store_or_an_unbound_library_alone() {
    let f = Fixture::new();
    f.create(false);
    assert_eq!(fs::read_dir(&f.data).unwrap().count(), 0);
    let _store = f.store();
    let (db, meta) = f.library(b"immutable");
    let binding = f.data.join("files/library-id");
    fs::rename(&binding, f.path("original")).unwrap();
    f.create(false);
    assert!(!binding.exists());
    fs::rename(f.path("original"), &binding).unwrap();
    db.execute_batch("UPDATE file_standalone_key SET key=zeroblob(32)")
        .unwrap();
    f.create(false);
    db.execute("UPDATE file_standalone_key SET key=?1", [&[8u8; 32][..]])
        .unwrap();
    let object = f.data.join(format!(
        "files/objects/{}/{}.bin",
        &meta.sha256[..2],
        meta.sha256
    ));
    fs::rename(&object, f.path("bytes")).unwrap();
    f.create(false);
    fs::write(&object, b"mutations").unwrap();
    vapor_os::object_dir::read_only(&fs::File::open(&object).unwrap()).unwrap();
    f.create(false);
    assert_eq!(fs::read(&object).unwrap(), b"mutations");
    assert_eq!(
        fs::read_dir(f.data.join("files/unknown")).unwrap().count(),
        0
    );
}

#[test]
fn sync_recovery_checks_the_endpoint_and_actor_before_reading_local_credentials() {
    let f = Fixture::new();
    for (name, value, message) in [
        (
            "VAPOR_DAEMON_URL",
            "http://127.0.0.1:1",
            "default local Vapor host",
        ),
        ("VAPOR_CLOUD_TOKEN", "fixture", "person's local client"),
        ("VAPOR_SESSION_ID", "fixture", "person's local client"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .env_clear()
            .env("HOME", &f.home)
            .env(name, value)
            .current_dir(f.root.path())
            .args(["sync", "status"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(!stderr.contains("local-token"));
    }
}

#[test]
fn backup_never_overwrites_a_destination_or_accepts_scoped_callers() {
    let f = Fixture::new();
    let _store = f.store();
    let create = ["create", "--key-file", "keys/key", "--to", "copy"];
    let status = f
        .command()
        .env("VAPOR_SESSION_ID", "fixture")
        .args(create)
        .output()
        .unwrap();
    assert!(!status.status.success());
    assert!(!f.path("copy").exists());
    assert!(!f.path("keys/key").exists());
    f.run(&["create", "--key-file", "key", "--to", "copy"], false);
    assert!(!f.path("key").exists());
    f.run(
        &[
            "create",
            "--key-file",
            "keys/key",
            "--to",
            "home/.local/share/vapor/snapshot",
        ],
        false,
    );
    f.create(true);
    let original = fs::read(f.path("copy")).unwrap();
    f.run(&create, false);
    f.run(
        &["create", "--key-file", "keys/other", "--to", "copy"],
        false,
    );
    assert!(!f.path("keys/other").exists());
    assert_eq!(fs::read(f.path("copy")).unwrap(), original);
    f.verify(true);
    f.run(
        &[
            "restore",
            "--from",
            "copy",
            "--key-file",
            "keys/key",
            "--to",
            "home/.local/share/vapor/recovery",
        ],
        false,
    );
    assert!(!f.data.join("recovery").exists());
    fs::create_dir(f.path("new")).unwrap();
    let restore = [
        "restore",
        "--from",
        "copy",
        "--key-file",
        "keys/key",
        "--to",
        "new",
    ];
    f.run(&restore, false);
    assert_eq!(fs::read_dir(f.path("new")).unwrap().count(), 0);
    fs::write(f.path("new/keep"), b"intact").unwrap();
    f.run(&restore, false);
    assert_eq!(fs::read(f.path("new/keep")).unwrap(), b"intact");
}
