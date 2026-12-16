// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run with scripts/check-sealed-flight.sh and the matching relay checkout.
//! Only the test control channel uses stdin. Every edit and file goes over
//! the two replicas' HTTP clients, with local SQLite and emulated R2.

use super::super::{
    Advertisement, Cache, Client, Delivery, Error, Field, FileId, Library, Origin, Policy,
    Readback, Reader, Result, Role, Route, VaporStore, hex, sync::JournalSync,
};
use super::{AuthenticatedHttp, FilesHttp, RelayHttp, Reply};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    time::Instant,
};
use vapor_device::{Freeze, GroupVersion, Hash, ServedAt};
use vapor_files::{FileKind, Way, library::Admission, sealed::SYNC_BLOCK};
use vapor_store::{
    sealed::{Writer, fixture},
    sqlite_ffi::SqliteConn,
};

const CLOCK: u64 = 500_000;
const NOTE: &str = "synthetic-flight-note-3271";
const ALIAS: &str = "synthetic-return-alias-8442";
const TITLE: &str = "synthetic-concurrent-title-1899";
const FILENAME: &str = "flight-trace-4410.bin";
const AFTER: &str = "synthetic-after-removal-0104";

struct Gate(Role);
impl Policy for Gate {
    fn qualified(&self, _: &Reader<'_>) -> bool {
        true
    }
    fn may_publish(&self, _: &FileId) -> bool {
        true
    }
    fn role(&self) -> Role {
        self.0
    }
}
#[derive(Default)]
struct Offline(usize);
impl RelayHttp for Offline {
    fn post(&mut self, _: &str, _: &[u8], _: usize) -> Result<Reply> {
        self.0 += 1;
        Err(Error::Transport)
    }
}

struct Workerd {
    process: Child,
    output: BufReader<ChildStdout>,
}
impl Workerd {
    fn start() -> Self {
        let relay = std::env::var_os("VAPOR_RELAY_ROOT").expect("Pass the relay checkout");
        let wasm = std::env::var_os("VAPOR_GROUP_WASM").expect("Build the group verifier");
        let mut process = Command::new("node")
            .arg("tests/support/sealed-flight/worker.mjs")
            .current_dir(relay)
            .env_clear()
            .env("VAPOR_GROUP_WASM", wasm)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TMPDIR", std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        Self { process, output }
    }
    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert!(
            self.output.read_line(&mut line).unwrap() > 0,
            "Worker shut down early"
        );
        serde_json::from_str(line.trim()).expect("Expected a worker control response")
    }
    fn call(&mut self, body: Value) -> Value {
        writeln!(self.process.stdin.as_mut().unwrap(), "{body}").unwrap();
        self.read()
    }
}
impl Drop for Workerd {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let outcome = self.process.wait();
        if !std::thread::panicking() {
            assert!(outcome.unwrap().success());
        }
    }
}

fn wire(version: &GroupVersion) -> String {
    String::from_utf8(version.encode()).unwrap()
}
fn bind(db: &VaporStore, reader: &Reader<'_>, port: u16) {
    db.bind_sync_account(&format!("https://127.0.0.1:{port}"), "fixture")
        .unwrap();
    db.pin_sealed_head(reader, None).unwrap();
}
fn transport<'a>(
    db: &'a VaporStore,
    reader: &'a Reader<'a>,
    port: u16,
    digit: &str,
) -> AuthenticatedHttp<'a> {
    AuthenticatedHttp::fixture(db, port, &format!("vpt_{}", digit.repeat(64)), reader).unwrap()
}
fn target(writer: &Writer<'_>, table: &str, key: &str, ms: u64) -> Field {
    Field {
        namespace: "personal".into(),
        table_name: table.into(),
        pk: if table == "mission" { "a" } else { "b" }.repeat(64),
        col_name: key.into(),
        col_hlc: format!("{ms:013}0000-{}", writer.stamp_suffix()),
        blob_refs: vec![],
    }
}
fn winner(db: &VaporStore, reader: &Reader<'_>, field: &Field, text: &str) {
    let item = db
        .sealed_winner(reader, field)
        .unwrap()
        .expect("missing protected field");
    let bytes = reader.open(&item).unwrap();
    assert!(
        bytes.as_slice() == text.as_bytes(),
        "private content differs"
    );
}
fn payload() -> Vec<u8> {
    let mut bytes = vec![0; 12 * SYNC_BLOCK];
    for (number, chunk) in bytes.chunks_mut(4096).enumerate() {
        chunk[..8].copy_from_slice(&(number as u64).to_le_bytes());
        chunk[10..37].fill((number % 251) as u8);
        chunk[4095] = 255;
    }
    bytes
}
fn connection(path: &Path) -> vapor_os::rusqlite::Connection {
    SqliteConn::open_file(path)
        .unwrap()
        .into_companion_connection()
}

// spec[verify files.sync.encrypted-blocks+2]
// spec[verify crypto.sync.column-sealed]
// spec[verify sync.sealed.companion-cutover]
#[test]
#[ignore = "requires the companion relay checkout and its local Worker runtime"]
fn paired_flight() {
    let started = Instant::now();
    let (pair, first, second) = fixture::pair();
    let primary = Writer::new(&pair, &first).unwrap();
    let other = Writer::new(&pair, &second).unwrap();
    let pair_ads = [primary.advertise(), other.advertise()];
    let cutoff = primary
        .end_legacy(&pair_ads, fixture::clock(3), ServedAt(3))
        .unwrap();
    let laptop = Writer::new(&cutoff, &first).unwrap();
    let phone = Writer::new(&cutoff, &second).unwrap();
    let ads = [laptop.advertise(), phone.advertise()];
    let desktop_gate = Gate(Role::Desktop);
    let phone_gate = Gate(Role::Phone);
    let start = || {
        let mut actor = Workerd::start();
        let ready = actor.read();
        let port = u16::try_from(ready["port"].as_u64().unwrap()).unwrap();
        let receipt = actor.call(json!({
        "cmd":"pair",
        "devices":[
            {"author":primary.author(),"signKey":hex(first.sign_key().0),"deviceId":"desktop","generation":"paired"},
            {"author":other.author(),"signKey":hex(second.sign_key().0),"deviceId":"phone","generation":"paired"}
        ],
        "genesis":wire(pair.versions()[0].version()), "join":wire(pair.head().version()),
        "joined":primary.head(),"ads":pair_ads,"cutoff":wire(cutoff.head().version())
    }));
        assert_eq!(
            receipt,
            json!({"refused":2,"legacyOff":true,"head":laptop.head()})
        );
        (actor, port, ready)
    };
    let (mut actor, port, ready) = start();
    println!(
        "Verified Wasm pairing, rejected incomplete and incompatible ads, and accepted signed cutoff."
    );
    let host = tempfile::tempdir().unwrap();
    let desktop_path = host.path().join("vapor.db");
    let cache_path = host.path().join("sealed.db");
    let peer = tempfile::tempdir().unwrap();
    let phone_path = peer.path().join("vapor.db");
    let mobile_path = peer.path().join("sealed.db");
    let note = target(&laptop, "mission", "note", CLOCK);
    let alias = target(&laptop, "session", "alias", CLOCK + 1);
    let attachment = target(&laptop, "mission", "attachment", CLOCK + 2);
    let title = target(&phone, "mission", "title", 80);
    let queued_at = Instant::now();

    // Both the file and the two fields are staged while disconnected.
    let (meta, anchor, terminal, expected_sha) = {
        let db = VaporStore::open(&desktop_path, "desktop").unwrap();
        bind(&db, laptop.reader(), port);
        let mut incompatible = ads.clone();
        incompatible[1].capability = "legacy".into();
        assert!(JournalSync::new(&db, &laptop, &desktop_gate, &incompatible).is_err());
        assert!(JournalSync::new(&db, &laptop, &desktop_gate, &pair_ads).is_err());
        let mut raw = connection(&desktop_path);
        let lib = Library::open(host.path(), &mut raw, [11; 32]).unwrap();
        let data = payload();
        let expected_sha = hex(Hash::of(&data).0);
        let (meta, _) = lib
            .ingest(
                &mut raw,
                &data[..],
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
        assert_eq!(meta.sha256, expected_sha);
        assert_eq!(meta.blocks.len(), 12);
        drop(data);
        let origin = Origin {
            library: &lib,
            source: &raw,
        };
        let conn = connection(&cache_path);
        let cache = Cache::open(host.path(), &conn).unwrap();
        assert!(Client::new(&db, &cache, laptop.reader(), &ads[..1], &desktop_gate).is_err());
        let app = Client::new(&db, &cache, laptop.reader(), &ads, &desktop_gate).unwrap();
        db.queue_sealed_field(&laptop, note.clone(), NOTE.as_bytes())
            .unwrap();
        db.queue_sealed_field(&laptop, alias.clone(), ALIAS.as_bytes())
            .unwrap();
        let anchor = app.prepare(origin, &meta.id, &attachment).unwrap();
        let sync = JournalSync::new(&db, &laptop, &desktop_gate, &ads).unwrap();
        assert_eq!(
            sync.step(&mut Offline::default(), CLOCK + 2),
            Err(Error::Transport)
        );
        assert_eq!(db.sealed_progress(laptop.reader()).unwrap().pending, 2);
        assert_eq!(db.outbox_len().unwrap(), 0);
        winner(&db, laptop.reader(), &note, NOTE);
        winner(&db, laptop.reader(), &alias, ALIAS);

        // Another member edits a different column on the same Mission.
        let mobile = VaporStore::open(&phone_path, "phone").unwrap();
        bind(&mobile, phone.reader(), port);
        let signed = mobile
            .queue_sealed_field(&phone, title.clone(), TITLE.as_bytes())
            .unwrap();
        let mut http = transport(&mobile, phone.reader(), port, "1");
        let progress = JournalSync::new(&mobile, &phone, &phone_gate, &ads)
            .unwrap()
            .step(&mut http, 100)
            .unwrap();
        assert_eq!(
            (
                progress.pushed,
                progress.journal.cursor,
                progress.journal.pending
            ),
            (1, 1, 0)
        );

        let mut http = transport(&db, laptop.reader(), port, "0");
        let mut relay = FilesHttp::new(&mut http, &anchor, laptop.reader(), &db).unwrap();
        assert!(matches!(
            app.publish(origin, &laptop, &anchor, &mut relay),
            Err(Error::Limit)
        ));
        assert_eq!(db.sealed_progress(laptop.reader()).unwrap().pending, 2);
        assert!(
            db.sealed_winner(laptop.reader(), &attachment)
                .unwrap()
                .is_none()
        );
        assert!(app.pending().unwrap() == [anchor]);
        assert_eq!(signed.ictr, 1);
        (meta, anchor, signed.hash(), expected_sha)
    };
    println!(
        "Interrupted PUT 8 before the attachment reached the journal. Reopening both local stores."
    );
    {
        let db = VaporStore::open(&desktop_path, "desktop").unwrap();
        let mut raw = connection(&desktop_path);
        let lib = Library::open(host.path(), &mut raw, [11; 32]).unwrap();
        let origin = Origin {
            library: &lib,
            source: &raw,
        };
        let conn = connection(&cache_path);
        let cache = Cache::open(host.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, laptop.reader(), &ads, &desktop_gate).unwrap();
        assert!(app.pending().unwrap() == [anchor]);
        let mut http = transport(&db, laptop.reader(), port, "0");
        let mut relay = FilesHttp::new(&mut http, &anchor, laptop.reader(), &db).unwrap();
        let item = app.publish(origin, &laptop, &anchor, &mut relay).unwrap();
        assert_eq!(item.field.blob_refs, [hex(anchor.root)]);
        assert!(app.pending().unwrap().is_empty());
        assert_eq!(
            app.sync_attachments(origin, &laptop, &mut http, CLOCK + 2),
            Err(Error::Transport)
        );
        // The actor committed all three items, but the response was lost.
        let state = db.sealed_progress(laptop.reader()).unwrap();
        assert_eq!((state.cursor, state.pending), (1, 3));
        winner(&db, laptop.reader(), &title, TITLE);
    }
    {
        let db = VaporStore::open(&desktop_path, "desktop").unwrap();
        let mut http = transport(&db, laptop.reader(), port, "0");
        let sync = JournalSync::new(&db, &laptop, &desktop_gate, &ads).unwrap();
        let r = sync.step(&mut http, CLOCK + 2).unwrap();
        assert_eq!(
            (
                r.pushed,
                r.pulled,
                r.journal.cursor,
                r.journal.pending,
                r.more
            ),
            (0, 3, 4, 0, false)
        );
        assert_eq!(db.outbox_len().unwrap(), 0);
        assert_eq!(db.sync_watermark_seq().unwrap(), 0);
        winner(&db, laptop.reader(), &title, TITLE);
        winner(&db, laptop.reader(), &note, NOTE);
        winner(&db, laptop.reader(), &alias, ALIAS);
    }
    let upload_ms = queued_at.elapsed().as_millis();
    host.close().unwrap();
    assert!(!desktop_path.exists());
    println!(
        "Recovered the missing response through an authenticated pull. Origin directory closed before phone fetch."
    );

    let rotate = laptop.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let owner = Writer::new(&rotate, &first).unwrap();
    let mobile = Writer::new(&rotate, &second).unwrap();
    let fresh_ads = [owner.advertise(), mobile.advertise()];
    let receive_at = Instant::now();
    {
        let db = VaporStore::open(&phone_path, "phone").unwrap();
        let sync = JournalSync::new(&db, &phone, &phone_gate, &ads).unwrap();
        let mut http = transport(&db, phone.reader(), port, "1");
        let step = sync.step(&mut http, 100).unwrap();
        assert_eq!(
            (
                step.pulled,
                step.journal.cursor,
                step.journal.held,
                step.journal.pending
            ),
            (3, 4, 3, 0)
        );
        assert!(db.sealed_winner(phone.reader(), &note).unwrap().is_none());
        assert!(
            db.sealed_winner(phone.reader(), &attachment)
                .unwrap()
                .is_none()
        );
    }
    {
        let db = VaporStore::open(&phone_path, "phone").unwrap();
        let sync = JournalSync::new(&db, &phone, &phone_gate, &ads).unwrap();
        let mut http = transport(&db, phone.reader(), port, "1");
        let released = sync.step(&mut http, CLOCK + 2).unwrap();
        assert_eq!(
            (
                released.pulled,
                released.journal.held,
                released.journal.cursor
            ),
            (0, 0, 4)
        );
        winner(&db, phone.reader(), &note, NOTE);
        winner(&db, phone.reader(), &alias, ALIAS);
        winner(&db, phone.reader(), &title, TITLE);
        let r = actor.call(json!({"cmd":"rotate","record":wire(rotate.head().version())}));
        assert_eq!(r, json!({"head":mobile.head(),"epoch":mobile.key_epoch()}));
        assert_ne!(laptop.key_epoch(), mobile.key_epoch());
        assert_eq!(sync.step(&mut http, CLOCK + 2), Err(Error::Denied));
        db.pin_sealed_head(mobile.reader(), Some(&phone.head()))
            .unwrap();
        assert_eq!(sync.step(&mut http, CLOCK + 2), Err(Error::Denied));
        let conn = connection(&mobile_path);
        let cache = Cache::open(peer.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, mobile.reader(), &fresh_ads, &phone_gate).unwrap();
        let reference = app.resolve(&attachment).unwrap();
        assert!(*reference.anchor() == anchor);
        let mut http = transport(&db, mobile.reader(), port, "1");
        let mut relay = FilesHttp::new(&mut http, &anchor, mobile.reader(), &db).unwrap();
        assert_eq!(relay.generation(&anchor), Err(Error::Denied));
        let approved = actor.call(json!({"cmd":"history","group":laptop.group_id(),
            "epoch":laptop.key_epoch(),"root":hex(anchor.root)}));
        assert_eq!(approved, json!({"allowed":true}));
        let mut output = vec![];
        assert_eq!(
            app.open(&reference, &mut relay, &mut output),
            Err(Error::Limit)
        );
        assert!(output.is_empty());
    }
    println!(
        "Released three held fields after restart, rotated the group, refused the stale head and unauthorized history. Interrupted GET 10 returned zero plaintext bytes."
    );
    {
        let db = VaporStore::open(&phone_path, "phone").unwrap();
        let conn = connection(&mobile_path);
        let cache = Cache::open(peer.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, mobile.reader(), &fresh_ads, &phone_gate).unwrap();
        let reference = app.resolve(&attachment).unwrap();
        let mut http = transport(&db, mobile.reader(), port, "1");
        let mut relay = FilesHttp::new(&mut http, &anchor, mobile.reader(), &db).unwrap();
        let mut bytes = Vec::new();
        app.open(&reference, &mut relay, &mut bytes).unwrap();
        assert!(bytes == payload());
        assert_eq!(hex(Hash::of(&bytes).0), expected_sha);
        let verified = app.metadata(&reference).unwrap();
        assert!(
            verified.id == meta.id
                && verified.blocks == meta.blocks
                && verified.sha256 == expected_sha
        );
        let generation = relay.generation(&anchor).unwrap();
        let (_, object) = relay
            .readback(&anchor, generation, anchor.root, 8192)
            .unwrap();
        assert_eq!(object.digest(), anchor.root);
        assert_eq!(db.outbox_len().unwrap(), 0);
    }
    {
        let db = VaporStore::open(&phone_path, "phone").unwrap();
        let conn = connection(&mobile_path);
        let cache = Cache::open(peer.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, mobile.reader(), &fresh_ads, &phone_gate).unwrap();
        let reference = app.resolve(&attachment).unwrap();
        let mut offline = Offline::default();
        let mut relay = FilesHttp::new(&mut offline, &anchor, mobile.reader(), &db).unwrap();
        let mut out = Vec::new();
        app.open(&reference, &mut relay, &mut out).unwrap();
        assert_eq!(offline.0, 0);
        assert!(out == payload());
        winner(&db, mobile.reader(), &note, NOTE);
        winner(&db, mobile.reader(), &alias, ALIAS);
    }
    let receive_ms = receive_at.elapsed().as_millis();
    println!(
        "Compared every byte, the SHA-256, and all 12 block IDs. The phone opened its cached copy offline after a restart."
    );
    let removed = owner
        .remove(
            second.device(),
            vec![Freeze {
                device: second.device(),
                ictr: 1,
                ihash: Hash(super::decode(&terminal).unwrap()),
            }],
            fixture::clock(5),
            ServedAt(5),
        )
        .unwrap();
    let survivor = Writer::new(&removed, &first).unwrap();
    assert!(Writer::new(&removed, &second).is_err());
    let result = actor.call(json!({"cmd":"remove","record":wire(removed.head().version())}));
    assert_eq!(
        result,
        json!({"head":survivor.head(),"denied":true,"freezes":[
        {"author":mobile.author(),"ictr":1,"ihash":terminal}]})
    );
    {
        let db = VaporStore::open(&phone_path, "phone").unwrap();
        let sync = JournalSync::new(&db, &mobile, &phone_gate, &fresh_ads).unwrap();
        let mut http = transport(&db, mobile.reader(), port, "1");
        assert_eq!(sync.step(&mut http, CLOCK + 3), Err(Error::Denied));
        let mut relay = FilesHttp::new(&mut http, &anchor, mobile.reader(), &db).unwrap();
        assert_eq!(relay.generation(&anchor), Err(Error::Denied));
    }
    // A fresh surviving replica restores the signed prefix using only its
    // authenticated chain and device key. The source file is unavailable.
    {
        let db = VaporStore::open_in_memory("fresh").unwrap();
        bind(&db, survivor.reader(), port);
        let mut http = transport(&db, survivor.reader(), port, "0");
        let sync =
            JournalSync::new(&db, &survivor, &desktop_gate, &[survivor.advertise()]).unwrap();
        let initial = sync.step(&mut http, CLOCK + 3).unwrap();
        assert_eq!(
            (
                initial.pulled,
                initial.journal.cursor,
                initial.journal.waiting_for_freeze,
                initial.journal.conflicting_freezes,
                initial.journal.excluded
            ),
            (4, 4, 0, 0, 0)
        );
        winner(&db, survivor.reader(), &note, NOTE);
        winner(&db, survivor.reader(), &title, TITLE);
        winner(&db, survivor.reader(), &alias, ALIAS);
        let old = db
            .sealed_winner(survivor.reader(), &attachment)
            .unwrap()
            .unwrap();
        assert_eq!(old.field.blob_refs, [hex(anchor.root)]);
        let revision = target(&survivor, "mission", "note", CLOCK + 10);
        let post = db
            .queue_sealed_field(&survivor, revision.clone(), AFTER.as_bytes())
            .unwrap();
        let step = sync.step(&mut http, CLOCK + 10).unwrap();
        assert_eq!(
            (step.journal.cursor, step.journal.pending, step.pushed),
            (5, 0, 1)
        );
        assert!(mobile.reader().open(&post).is_err());
        winner(&db, survivor.reader(), &revision, AFTER);
    }
    let mut stats = actor.call(json!({"cmd":"stats"}));
    drop(actor);
    let opaque = stats.as_object_mut().unwrap().remove("inspected").unwrap();
    let inspected = opaque.as_str().unwrap();
    for marker in [NOTE, ALIAS, TITLE, FILENAME, AFTER, &expected_sha] {
        assert!(
            !inspected.contains(marker),
            "private material in relay journal or file object names"
        );
    }
    let actions = stats.as_object_mut().unwrap().remove("traces").unwrap();
    let traces = actions.as_array().unwrap();
    assert_eq!(stats["objects"], 14);
    assert_eq!(stats["fields"], 1);
    assert_eq!(stats["history"]["seq"], 5);
    assert_eq!(stats["versions"], 5);
    assert_eq!(stats["puts"], 15);
    assert_eq!(stats["gets"], 16);
    assert_eq!(stats["lostPush"], true);
    assert_eq!(stats["journalPushes"], 3);
    assert_eq!(stats["reservations"], json!([12, 5, 1, 1]));
    assert_eq!(traces.iter().filter(|r| r["status"] == 429).count(), 2);
    assert_eq!(traces.iter().filter(|r| r["shouldDrop"] == true).count(), 1);
    let sum = |k: &str| traces.iter().map(|r| r[k].as_u64().unwrap()).sum::<u64>();
    println!(
        "FLIGHT {}",
        json!({
            "stats":stats,"fileBytes":12*SYNC_BLOCK,"sourceAndReceivedSha256":expected_sha,
            "wasm":ready["wasm"],"httpCalls":traces.len(),"requestBodies":sum("sent"),
            "routeResponseBodies":sum("received"),"originUnavailable":true,"offlineReopenHttpCalls":0,
            "uploadAndRestartMs":upload_ms,"receiveAndRestartMs":receive_ms,
            "localElapsedMs":started.elapsed().as_millis(),
            "interruptedPut":8,"interruptedGet":10,"releaseAfterRestart":3,"removedPeerDenied":true,
            "recoveredFromAuthenticatedPull":true
        })
    );
    println!("HTTP_TRACE {actions}");
    let (actor, port, _) = start();
    standalone_file(actor, port, &laptop, &phone, &ads);
}

// spec[verify files.sync.only-vapor-files]
// spec[verify files.sync.encrypted-blocks+2]
fn standalone_file(
    mut actor: Workerd,
    port: u16,
    laptop: &Writer<'_>,
    phone: &Writer<'_>,
    ads: &[Advertisement],
) {
    let desktop_gate = Gate(Role::Desktop);
    let phone_gate = Gate(Role::Phone);
    let host = tempfile::tempdir().unwrap();
    let path = host.path().join("vapor.db");
    let mut data = vec![b'.'; 7 * SYNC_BLOCK + 37];
    for (n, line) in data.chunks_mut(2048).enumerate() {
        line[..8].copy_from_slice(&(n as u64).to_le_bytes());
        *line.last_mut().unwrap() = b'\n';
    }
    {
        let db = VaporStore::open(&path, "desktop").unwrap();
        bind(&db, laptop.reader(), port);
        let mut raw = connection(&path);
        let lib = Library::open(host.path(), &mut raw, [12; 32]).unwrap();
        let (meta, held) = lib
            .ingest(
                &mut raw,
                &data[..],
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
        let app = Client::new(&db, &cache, laptop.reader(), ads, &desktop_gate).unwrap();
        let staged = app.stage_file(origin, laptop, &meta.id, 100).unwrap();
        let mut http = transport(&db, laptop.reader(), port, "0");
        assert_eq!(
            app.send_file(origin, laptop, &staged.anchor, &mut http, 100),
            Err(Error::Limit)
        );
        assert_eq!(db.sealed_progress(laptop.reader()).unwrap().pending, 0);
        assert_eq!(
            app.upload_status(origin, &staged.anchor).unwrap(),
            Delivery {
                key: staged.key,
                delivered: false,
                offline: false,
            }
        );
    }
    // Drop even the opaque key before resuming. Both sides of the local
    // journal transaction must remain discoverable after a restart.
    for signed in [false, true] {
        let db = VaporStore::open(&path, "desktop").unwrap();
        let mut raw = connection(&path);
        let lib = Library::open(host.path(), &mut raw, [12; 32]).unwrap();
        let origin = Origin {
            library: &lib,
            source: &raw,
        };
        let conn = connection(&host.path().join("sealed.db"));
        let cache = Cache::open(host.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, laptop.reader(), ads, &desktop_gate).unwrap();
        let pending = app.pending().unwrap();
        let waiting = db
            .sealed_recovery(laptop.reader(), &laptop.author(), 0, 1)
            .unwrap();
        let key = if signed {
            assert!(pending.is_empty());
            assert_eq!(waiting.len(), 1);
            waiting[0].field.pk.clone()
        } else {
            assert!(waiting.is_empty());
            assert_eq!(pending.len(), 1);
            app.upload_status(origin, &pending[0]).unwrap().key
        };
        assert!(
            db.sealed_files_after(laptop.reader(), None, 1)
                .unwrap()
                .is_empty()
        );
        let mut http = transport(&db, laptop.reader(), port, "0");
        let anchor = app.retry_file(origin, &key).unwrap();
        let sent = app.send_file(origin, laptop, &anchor, &mut http, 100);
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
        } else {
            assert_eq!(sent, Err(Error::Transport));
        }
        assert_eq!(db.outbox_len().unwrap(), 0);
    }
    host.close().unwrap();
    let peer = tempfile::tempdir().unwrap();
    for step in 0..3 {
        let db = VaporStore::open(&peer.path().join("vapor.db"), "phone").unwrap();
        let mut http = if step == 0 {
            bind(&db, phone.reader(), port);
            let mut http = transport(&db, phone.reader(), port, "1");
            let pull = JournalSync::read_only(&db, phone.reader(), &phone_gate, ads).unwrap();
            assert_eq!(pull.step(&mut http, 100).unwrap().pulled, 1);
            Some(http)
        } else if step == 1 {
            Some(transport(&db, phone.reader(), port, "1"))
        } else {
            None
        };
        let conn = connection(&peer.path().join("sealed.db"));
        let cache = Cache::open(peer.path(), &conn).unwrap();
        let app = Client::new(&db, &cache, phone.reader(), ads, &phone_gate).unwrap();
        let files = db.sealed_files_after(phone.reader(), None, 1).unwrap();
        let key = &files[0].field.pk;
        assert_eq!(
            app.file_status(key).unwrap(),
            Delivery {
                key: key.clone(),
                delivered: true,
                offline: step == 2
            }
        );
        let mut out = Vec::new();
        if let Some(http) = http.as_mut() {
            let opened = app.open_file(key, http, None, &mut out);
            if step == 0 {
                assert_eq!(opened, Err(Error::Limit));
                assert!(out.is_empty());
                continue;
            }
            assert_eq!(opened, Ok(Route::Hosted));
        } else {
            app.open_file_offline(key, &mut out).unwrap();
        }
        assert!(out == data);
        assert!(app.file_status(key).unwrap().offline);
    }
    let stats = actor.call(json!({"cmd":"stats"}));
    assert_eq!(stats["opaqueRoutes"], json!(["file.manifest"]));
    assert_eq!(stats["objects"], 10);
    assert_eq!(stats["puts"], 11);
    assert_eq!(stats["gets"], 11);
    assert_eq!(stats["journalPushes"], 1);
    assert_eq!(stats["lostPush"], true);
    let inspected = stats["inspected"].as_str().unwrap();
    assert!(!inspected.contains(FILENAME));
    assert!(!inspected.contains(&hex(Hash::of(&data).0)));
    println!(
        "One file recovered after three interruptions, reopened offline, and sent one journal write."
    );
}
