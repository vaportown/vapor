// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The sender closes its database and deletes its library. The receiver
//! learns the file key from the journal and reopens after relay shutdown.

use super::*;
use crate::sealed_files::http::{FileAccount, PairedFiles};
use vapor_store::sealed::{DeviceKeys, Pairing};

/// Test pairing metadata and an independent checksum. No file bytes or
/// key material pass from the sender to the receiver in this fixture.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Pair {
    pub port: u16,
    pub group: String,
    pub head: String,
    pub packets: Vec<Vec<u8>>,
    pub members: Vec<Advertisement>,
}

impl Pair {
    fn install<'a>(&self, db: &'a VaporStore, keys: &DeviceKeys, fresh: bool) -> FileAccount<'a> {
        let origin = format!("https://127.0.0.1:{}", self.port);
        if fresh {
            db.bind_sync_account(&origin, "fixture").unwrap();
        }
        let trusted = Pairing {
            origin: &origin,
            account: "fixture",
            group_id: &self.group,
            head: &self.head,
            device: &keys.device(),
        };
        let packets = self.packets.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let previous = (!fresh).then_some(self.head.as_str());
        let account = FileAccount::install(db, trusted, previous, &packets).unwrap();
        assert!(!db.legacy_content_allowed().unwrap());
        account
    }

    fn http<'a>(&self, files: &'a PairedFiles<'_>, digit: &str) -> AuthenticatedHttp<'a> {
        files
            .connect(&format!("vpt_{}", digit.repeat(64)))
            .unwrap()
            .test_loopback(self.port)
            .unwrap()
    }
}

struct Selection(FileId);
impl Policy for Selection {
    fn qualified(&self, _: &Reader<'_>) -> bool {
        true
    }
    fn may_publish(&self, id: &FileId) -> bool {
        id == &self.0
    }
    fn role(&self) -> Role {
        Role::Desktop
    }
}

fn publish(pair: &Pair, keys: &DeviceKeys, data: &[u8]) {
    let host = tempfile::tempdir().unwrap();
    let path = host.path().join("vapor.db");
    let selected = {
        let db = VaporStore::open(&path, "desktop").unwrap();
        let account = pair.install(&db, keys, true);
        let mut raw = connection(&path);
        let lib = Library::open(host.path(), &mut raw, [12; 32]).unwrap();
        let (meta, held) = lib
            .ingest(
                &mut raw,
                data,
                Admission {
                    kind: FileKind::Other,
                    way: Way::Imported,
                    mime: "application/octet-stream",
                    name: FILENAME,
                    actor: "person",
                    host: "source",
                    now: 1,
                    holder: None,
                    signed_in_page: false,
                },
                data.len() as u64,
            )
            .unwrap();
        assert_eq!(held, None);
        let origin = Origin {
            library: &lib,
            source: &raw,
        };
        let conn = connection(&host.path().join("sealed.db"));
        let cache = Cache::open(host.path(), &conn).unwrap();
        let selected = Selection(meta.id);
        let session = account
            .open(keys, &pair.members, &selected, &cache)
            .unwrap();
        let staged = session.stage(origin, &selected.0, 100).unwrap();
        let mut http = pair.http(&session, "0");
        assert_eq!(
            session.send(origin, &staged.key, &mut http, 100),
            Err(Error::Limit)
        );
        assert_eq!(
            session.next_upload(origin).unwrap(),
            Some(Delivery {
                key: staged.key,
                delivered: false,
                offline: false,
            })
        );
        selected
    };

    // Forget even the opaque transfer key. Recover both an incomplete
    // upload and a signed manifest whose first receipt was lost.
    for signed in [false, true] {
        let db = VaporStore::open(&path, "desktop").unwrap();
        let account = pair.install(&db, keys, false);
        let mut raw = connection(&path);
        let lib = Library::open(host.path(), &mut raw, [12; 32]).unwrap();
        let origin = Origin {
            library: &lib,
            source: &raw,
        };
        let conn = connection(&host.path().join("sealed.db"));
        let cache = Cache::open(host.path(), &conn).unwrap();
        let session = account
            .open(keys, &pair.members, &selected, &cache)
            .unwrap();
        let app = session.client().unwrap();
        let waiting = session.next_upload(origin).unwrap().unwrap();
        assert!(!waiting.delivered);
        assert_eq!(waiting.offline, signed);
        assert_eq!(app.pending().unwrap().is_empty(), signed);
        assert!(session.delivered_after(None, 1).unwrap().is_empty());
        let mut http = pair.http(&session, "0");
        let key = waiting.key;
        let sent = session.send(origin, &key, &mut http, 100);
        let status = app.file_status(&key).unwrap();
        assert_eq!(
            status,
            Delivery {
                key,
                delivered: signed,
                offline: true
            }
        );
        if signed {
            assert_eq!(sent, Ok(status));
            assert!(session.next_upload(origin).unwrap().is_none());
        } else {
            assert_eq!(sent, Err(Error::Transport));
        }
        assert_eq!(db.outbox_len().unwrap(), 0);
    }
    host.close().unwrap();
    assert!(!path.exists());
}

fn receive(pair: &Pair, path: &Path, step: u8, expected: &str) {
    let (_, wrong, keys) = fixture::pair();
    let path_db = path.join("vapor.db");
    #[cfg(not(feature = "surface"))]
    let db = VaporStore::open(&path_db, "phone").unwrap();
    #[cfg(not(feature = "surface"))]
    let account = pair.install(&db, &keys, step == 0);
    #[cfg(feature = "surface")]
    let replica = crate::mobile_replica::SurfaceReplica::open(
        "phone".into(),
        path_db.to_str().unwrap().into(),
    )
    .unwrap();
    #[cfg(feature = "surface")]
    let install = |previous: Option<&str>| {
        let trusted = Pairing {
            origin: &format!("https://127.0.0.1:{}", pair.port),
            account: "fixture",
            group_id: &pair.group,
            head: &pair.head,
            device: &keys.device(),
        };
        let packets = pair.packets.iter().map(Vec::as_slice).collect::<Vec<_>>();
        replica.install_file_account(trusted, previous, &packets)
    };
    // Simulate the sign-in and admission pull in process. All encrypted
    // journal and file requests go through the companion Worker.
    #[cfg(feature = "surface")]
    let sign_in = || {
        let origin = format!("https://127.0.0.1:{}", pair.port);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let page = runtime.block_on(replica.sync_read_only_fixture(&origin, "fixture"));
        assert_eq!(page.status, 200);
        assert!(page.write_error.is_none() && !page.more);
    };
    #[cfg(feature = "surface")]
    let account = if step == 0 {
        assert!(matches!(install(None), Err(Error::Denied)));
        sign_in();
        install(None).unwrap()
    } else {
        install(Some(&pair.head)).unwrap()
    };
    let conn = connection(&path.join("sealed.db"));
    let cache = Cache::open(path, &conn).unwrap();
    let policy = Gate(Role::Phone);
    assert!(matches!(
        account.open(&wrong, &pair.members, &policy, &cache),
        Err(Error::Denied)
    ));
    let session = account.open(&keys, &pair.members, &policy, &cache).unwrap();
    let app = session.client().unwrap();
    let mut http = (step < 2).then(|| pair.http(&session, "1"));
    if step == 0 {
        assert_eq!(session.pull(http.as_mut().unwrap(), 100).unwrap().pulled, 1);
    }
    let list = session.delivered_after(None, 2).unwrap();
    assert_eq!(list.len(), 1);
    let key = &list[0];
    assert!(session.delivered_after(Some(key), 1).unwrap().is_empty());
    assert_eq!(
        app.file_status(key).unwrap(),
        Delivery {
            key: key.clone(),
            delivered: true,
            offline: step == 2,
        }
    );
    let mut out = Vec::new();
    if let Some(http) = http.as_mut() {
        let opened = app.open_file(key, http, None, &mut out);
        if step == 0 {
            assert_eq!(opened, Err(Error::Limit));
            assert!(out.is_empty());
            assert!(!app.file_status(key).unwrap().offline);
            return;
        }
        assert_eq!(opened, Ok(Route::Hosted));
    } else {
        app.open_file_offline(key, &mut out).unwrap();
    }
    assert_eq!(hex(Hash::of(&out).0), expected);
    assert!(app.file_status(key).unwrap().offline);
    // Revoke access from the workspace while both the cache and a transport
    // are open. A new sign-in may reopen the verified copy without a relay.
    #[cfg(feature = "surface")]
    if step == 2 {
        let mut transport = pair.http(&session, "1");
        replica.suspend_access().unwrap();
        assert!(matches!(install(Some(&pair.head)), Err(Error::Denied)));
        assert!(matches!(
            transport.post(crate::sealed_files::sync::PULL, b"{}", 128),
            Err(Error::Denied)
        ));
        assert!(session.delivered_after(None, 1).is_err());
        out.clear();
        assert!(app.open_file_offline(key, &mut out).is_err());
        assert!(out.is_empty());
        sign_in();
        assert!(app.open_file_offline(key, &mut out).is_err());
        assert!(out.is_empty());
        let fresh = install(Some(&pair.head)).unwrap();
        let reopened = fresh.open(&keys, &pair.members, &policy, &cache).unwrap();
        reopened
            .client()
            .unwrap()
            .open_file_offline(key, &mut out)
            .unwrap();
        assert_eq!(hex(Hash::of(&out).0), expected);
    }
}

const FIXTURE: &str = "VAPOR_SEALED_TEST_INBOX";
const STEP: &str = "VAPOR_SEALED_TEST_STEP";

pub(super) fn simulator_receiver() -> bool {
    let Some(path) = std::env::var_os(FIXTURE) else {
        return false;
    };
    let path = Path::new(&path);
    let step = std::env::var(STEP).unwrap().parse::<u8>().unwrap();
    assert!(step < 3);
    let (pair, digest): (Pair, String) =
        serde_json::from_slice(&std::fs::read(path.join("pair.json")).unwrap()).unwrap();
    receive(&pair, path, step, &digest);
    println!("Receiver completed step {step}");
    true
}

fn run_receiver(pair: &Pair, path: &Path, step: u8, digest: &str) {
    let Ok(sim) = std::env::var("VAPOR_SEALED_IOS_SIMULATOR") else {
        return receive(pair, path, step, digest);
    };
    let executable = std::env::var_os("VAPOR_SEALED_TEST_EXECUTABLE").unwrap();
    let result = Command::new("xcrun")
        .args(["simctl", "spawn", &sim])
        .arg(executable)
        .args([
            "--ignored",
            "--exact",
            "sealed_files::http::flight::paired_flight",
            "--nocapture",
        ])
        .env(format!("SIMCTL_CHILD_{FIXTURE}"), path)
        .env(format!("SIMCTL_CHILD_{STEP}"), step.to_string())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && stdout.contains(&format!("Receiver completed step {step}")),
        "Simulator step {step} failed. {stdout} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    println!("Simulator completed step {step}");
}

// spec[verify files.sync.only-vapor-files]
// spec[verify files.sync.encrypted-blocks+2]
// spec[verify sync.sealed.companion-cutover]
pub(super) fn run(mut actor: Workerd, pair: Pair, keys: &DeviceKeys) {
    // On the simulator, cross a manifest page boundary (64 blocks).
    let blocks = if std::env::var_os("VAPOR_SEALED_IOS_SIMULATOR").is_some() {
        65
    } else {
        8
    };
    let size = if blocks == 65 {
        blocks * SYNC_BLOCK
    } else {
        7 * SYNC_BLOCK + 37
    };
    let mut data = vec![b'.'; size];
    for (n, line) in data.chunks_mut(2048).enumerate() {
        line[..8].copy_from_slice(&(n as u64).to_le_bytes());
        *line.last_mut().unwrap() = b'\n';
    }
    let digest = hex(Hash::of(&data).0);
    publish(&pair, keys, &data);
    drop(data);
    let peer = tempfile::tempdir().unwrap();
    std::fs::write(
        peer.path().join("pair.json"),
        serde_json::to_vec(&(&pair, &digest)).unwrap(),
    )
    .unwrap();
    run_receiver(&pair, peer.path(), 0, &digest);
    run_receiver(&pair, peer.path(), 1, &digest);
    let stats = actor.call(json!({"cmd":"stats"}));
    drop(actor);
    run_receiver(&pair, peer.path(), 2, &digest);
    let objects = blocks + blocks.div_ceil(vapor_files::sealed::MAX_REFS) + 1;
    assert_eq!(stats["opaqueRoutes"], json!(["file.manifest"]));
    assert_eq!(stats["objects"], objects);
    assert_eq!(stats["puts"], objects + 1);
    assert_eq!(stats["gets"], objects + 1);
    assert_eq!(stats["journalPushes"], 1);
    assert_eq!(stats["lostPush"], true);
    let inspected = stats["inspected"].as_str().unwrap();
    assert!(!inspected.contains(FILENAME));
    assert!(!inspected.contains(&digest));
    println!(
        "One file recovered after three interruptions, reopened offline, and sent one journal write."
    );
    println!("Verified {size} bytes, {objects} encrypted objects, SHA-256 {digest}");
}
