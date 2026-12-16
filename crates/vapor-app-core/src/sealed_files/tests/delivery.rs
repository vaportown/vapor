// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

#[cfg(feature = "sealed-http")]
mod paired;
use crate::sealed_files::http::{RelayHttp, Reply};
use proptest::{prelude::*, test_runner::TestRunner};
use vapor_files::sealed::MAX_MANIFEST_BYTES;

struct Access {
    live: Cell<bool>,
    allowed: Cell<bool>,
    direct: Cell<bool>,
}

impl Access {
    fn approved() -> Self {
        Self {
            live: Cell::new(true),
            allowed: Cell::new(true),
            direct: Cell::new(true),
        }
    }
}

impl Policy for Access {
    fn qualified(&self, _: &Reader<'_>) -> bool {
        self.live.get()
    }
    fn role(&self) -> Role {
        Role::Desktop
    }
    fn may_publish(&self, _: &FileId) -> bool {
        self.allowed.get()
    }
    fn may_transfer_direct(&self, _: &Digest, _: &Anchor) -> bool {
        self.direct.get()
    }
}

struct Source {
    dir: tempfile::TempDir,
    db: VaporStore,
    sql: Connection,
    library: Library,
    cache: Connection,
    id: FileId,
}

const CONTENT: &[u8] = b"synthetic local attachment";
const NOW: u64 = 15;

fn admission(name: &str) -> Admission<'_> {
    Admission {
        kind: FileKind::Other,
        way: Way::Imported,
        mime: "application/octet-stream",
        name,
        actor: "local",
        host: "desktop",
        now: 1,
        holder: None,
        signed_in_page: false,
    }
}

// spec[verify files.sync.only-vapor-files]
#[test]
fn an_unrelated_origin_or_open_sql_snapshot_cannot_authorize_upload() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let members = [writer.advertise(), peer.advertise()];
    let source = Source::new(writer.reader());
    let other = Source::new(writer.reader());
    let cache = source.cache();
    let gate = Access::approved();
    let app = Client::new(&source.db, &cache, writer.reader(), &members, &gate).unwrap();
    assert!(matches!(
        app.stage_file(other.origin(), &writer, &other.id, NOW),
        Err(Error::Denied)
    ));
    source
        .sql
        .execute_batch("BEGIN; SELECT id FROM file_manifest")
        .unwrap();
    assert!(matches!(
        app.stage_file(source.origin(), &writer, &source.id, NOW),
        Err(Error::Denied)
    ));
    source.sql.execute_batch("ROLLBACK").unwrap();
    assert!(app.pending().unwrap().is_empty());
    let staged = app
        .stage_file(source.origin(), &writer, &source.id, NOW)
        .unwrap();
    assert!(matches!(
        app.retry_file(other.origin(), &staged.key),
        Err(Error::Denied)
    ));
    let mut http = Pending {
        gate: &gate,
        writer: &writer,
        revoke: false,
        pushes: vec![],
    };
    assert_eq!(
        app.send_file(other.origin(), &writer, &staged.anchor, &mut http, NOW),
        Err(Error::Denied)
    );
    assert!(http.pushes.is_empty());
}

impl Source {
    fn new(reader: &Reader<'_>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vapor.db");
        let db = VaporStore::open(&path, "desktop").unwrap();
        bind(&db, reader);
        let mut sql = SqliteConn::open_file(&path)
            .unwrap()
            .into_companion_connection();
        let library = Library::open(dir.path(), &mut sql, [7; 32]).unwrap();
        let (meta, _) = library
            .ingest(
                &mut sql,
                CONTENT,
                admission("private.bin"),
                CONTENT.len() as u64,
            )
            .unwrap();
        Self {
            dir,
            db,
            sql,
            library,
            id: meta.id,
            cache: vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap(),
        }
    }

    fn origin(&self) -> Origin<'_> {
        Origin {
            library: &self.library,
            source: &self.sql,
        }
    }

    fn cache(&self) -> Cache<'_> {
        Cache::open(self.dir.path(), &self.cache).unwrap()
    }
}

struct Hosted<'a> {
    objects: &'a Objects,
    calls: usize,
}

// spec[verify files.placement.by-kind]
#[test]
fn a_sensitive_alias_revokes_the_staged_and_signed_copy_before_retry() {
    use vapor_files::{Placement, screening::Hold};
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let members = [writer.advertise(), peer.advertise()];
    let source = Source::new(writer.reader());
    let cache = source.cache();
    let gate = Access::approved();
    let app = Client::new(&source.db, &cache, writer.reader(), &members, &gate).unwrap();
    let origin = source.origin();
    let stage = || app.stage_file(origin, &writer, &source.id, NOW);
    let unsigned = stage().unwrap();
    let signed = stage().unwrap();
    let mut hosted = Objects::default();
    let item = app
        .publish(origin, &writer, &signed.anchor, &mut hosted)
        .unwrap();
    // An unfinished SELECT holds an implicit snapshot even in autocommit.
    let mut statement = source.sql.prepare("SELECT id FROM file_manifest").unwrap();
    let mut rows = statement.query([]).unwrap();
    assert!(rows.next().unwrap().is_some());
    let mut companion = SqliteConn::open_file(&source.dir.path().join("vapor.db"))
        .unwrap()
        .into_companion_connection();
    let (meta, reason) = source
        .library
        .ingest(
            &mut companion,
            CONTENT,
            admission(".env.local"),
            CONTENT.len() as u64,
        )
        .unwrap();
    assert_eq!(meta.id, source.id);
    assert_eq!(reason, Some(Hold::EnvironmentFile));
    assert_eq!(meta.placement, Placement::OriginOnly);
    assert!(source.sql.is_autocommit());
    assert!(matches!(
        app.retry_file(origin, &signed.key),
        Err(Error::Denied)
    ));
    drop(rows);
    assert!(matches!(stage(), Err(Error::Denied)));
    let mut http = Hosted {
        objects: &hosted,
        calls: 0,
    };
    for staged in [unsigned, signed] {
        assert!(matches!(
            app.retry_file(origin, &staged.key),
            Err(Error::Denied)
        ));
        assert_eq!(
            app.send_file(origin, &writer, &staged.anchor, &mut http, NOW),
            Err(Error::Denied)
        );
    }
    assert_eq!(http.calls, 0);
    assert_eq!(source.db.pending_sealed(&writer, 2).unwrap(), [item]);
}

struct Disconnected;
impl DirectSource for Disconnected {
    fn signer(&self) -> Digest {
        panic!("offline open requested a peer identity")
    }
    fn read(&mut self, _: &DirectRequest<'_>) -> Result<Option<Object>> {
        panic!("offline open requested ciphertext")
    }
}
impl RelayHttp for Hosted<'_> {
    fn post(&mut self, path: &str, body: &[u8], max_reply: usize) -> Result<Reply> {
        self.calls += 1;
        assert_eq!(path, "/api/relay/v2/sealed/files/get");
        let request: serde_json::Value = serde_json::from_slice(body).unwrap();
        let hash = http::decode(request["hash"].as_str().unwrap()).unwrap();
        let object = &self.objects.bytes[&hash];
        assert!(object.bytes.len() <= max_reply);
        Ok(Reply {
            status: 200,
            body: object.bytes.clone(),
            refs: object.refs.iter().copied().map(hex).collect(),
            generation: None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    Disconnected,
    Denied,
    Changed,
    Revoke,
    PeerSwap,
    Corrupt,
    BadRefs,
    Quota,
}

struct Link<'a> {
    source: &'a Client<'a>,
    peer: Digest,
    requester: Digest,
    gate: &'a Access,
    calls: usize,
    at: usize,
    fault: Failure,
}
impl DirectSource for Link<'_> {
    fn signer(&self) -> Digest {
        self.peer
    }
    fn read(&mut self, request: &DirectRequest<'_>) -> Result<Option<Object>> {
        self.calls += 1;
        let mut object = self.source.serve_file(self.requester, request)?;
        if self.calls == self.at {
            match self.fault {
                Failure::Disconnected => return Ok(None),
                Failure::Denied => return Err(Error::Denied),
                Failure::Changed => return Err(Error::Changed),
                Failure::Quota => return Err(Error::Limit),
                Failure::Corrupt => object.bytes[0] ^= 1,
                Failure::BadRefs => object.refs.push([0; 32]),
                Failure::Revoke => {
                    self.gate.direct.set(false);
                    return Ok(None);
                }
                Failure::PeerSwap => {
                    self.peer = [0; 32];
                    return Ok(None);
                }
            }
        }
        Ok(Some(object))
    }
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn every_object_boundary_rechecks_the_verified_peer_and_falls_back_only_on_disconnect() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let reader = Writer::new(&chain, &b).unwrap();
    let ads = [writer.advertise(), reader.advertise()];
    let origin = Source::new(writer.reader());
    let cache = origin.cache();
    let gate = Access::approved();
    let app = Client::new(&origin.db, &cache, writer.reader(), &ads, &gate).unwrap();
    let target = app
        .stage_file(origin.origin(), &writer, &origin.id, NOW)
        .unwrap();
    let anchor = target.anchor;
    let key = &target.key;
    let mut objects = Objects::default();
    let item = app
        .publish(origin.origin(), &writer, &anchor, &mut objects)
        .unwrap();
    let scope = DirectRequest {
        head: &reader.head(),
        key,
        item_hash: &item.hash(),
        anchor: &anchor,
        hash: anchor.root,
        max_bytes: MAX_MANIFEST_BYTES,
    };
    let who = b.sign_key().0;
    assert!(matches!(app.serve_file(who, &scope), Err(Error::Denied)));
    assert_eq!(objects.bytes.len(), 3);
    let echo = [(1, item)];
    origin
        .db
        .receive_sealed(writer.reader(), &echo, NOW, NOW)
        .unwrap();
    assert!(app.serve_file(who, &scope).is_ok());
    assert!(matches!(
        app.serve_file([0; 32], &scope),
        Err(Error::Denied)
    ));
    for key in ["/etc/example", &"0".repeat(64)] {
        let guess = DirectRequest { key, ..scope };
        assert!(matches!(
            app.serve_file([0; 32], &guess),
            Err(Error::Denied)
        ));
        gate.direct.set(false);
        assert!(matches!(app.serve_file(who, &guess), Err(Error::Denied)));
        gate.direct.set(true);
    }
    assert!(matches!(
        app.serve_file(a.sign_key().0, &scope),
        Err(Error::Denied)
    ));
    for wrong in [
        DirectRequest { head: "", ..scope },
        DirectRequest {
            key: "../private",
            ..scope
        },
        DirectRequest {
            item_hash: "",
            ..scope
        },
        DirectRequest {
            max_bytes: usize::MAX,
            ..scope
        },
        DirectRequest {
            anchor: &Anchor {
                root: [1; 32],
                ..anchor
            },
            ..scope
        },
    ] {
        assert!(app.serve_file(who, &wrong).is_err());
    }
    TestRunner::new(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })
    .run(&any::<Digest>(), |hash| {
        prop_assume!(!objects.bytes.contains_key(&hash));
        let request = DirectRequest { hash, ..scope };
        prop_assert!(matches!(app.serve_file(who, &request), Err(Error::Denied)));
        Ok(())
    })
    .unwrap();
    let mobile = VaporStore::open_in_memory("phone").unwrap();
    bind(&mobile, reader.reader());
    mobile
        .receive_sealed(reader.reader(), &echo, NOW, NOW)
        .unwrap();
    // One root, one page, and one block. Try each failure at all three
    // boundaries. The fourth position completes without any interruption.
    for fault in [
        Failure::Disconnected,
        Failure::Denied,
        Failure::Changed,
        Failure::Corrupt,
        Failure::BadRefs,
        Failure::Revoke,
        Failure::PeerSwap,
        Failure::Quota,
    ] {
        for at in 1..=4 {
            let peer_dir = tempfile::tempdir().unwrap();
            let sql = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
            let local = Cache::open(peer_dir.path(), &sql).unwrap();
            let access = Access::approved();
            let peer = Client::new(&mobile, &local, reader.reader(), &ads, &access).unwrap();
            let mut link = Link {
                source: &app,
                peer: a.sign_key().0,
                requester: who,
                gate: &access,
                calls: 0,
                at,
                fault,
            };
            let mut http = Hosted {
                objects: &objects,
                calls: 0,
            };
            let mut out = Vec::new();
            let opened = peer.open_file(key, &mut http, Some(&mut link), &mut out);
            let expected = match (fault, at) {
                (_, 4) => Ok(Route::Direct),
                (Failure::Disconnected, 1) => Ok(Route::Hosted),
                (Failure::Disconnected, _) => Ok(Route::Mixed),
                (Failure::Denied | Failure::PeerSwap | Failure::Revoke, _) => Err(Error::Denied),
                (Failure::Changed, _) => Err(Error::Changed),
                (Failure::Corrupt | Failure::BadRefs, _) => Err(Error::Invalid),
                (Failure::Quota, _) => Err(Error::Limit),
            };
            assert_eq!(opened, expected, "{fault:?} on object {at}");
            assert_eq!(link.calls, at.min(3));
            assert_eq!(
                http.calls,
                if matches!(fault, Failure::Disconnected) {
                    4 - at
                } else {
                    0
                }
            );
            let status = peer.file_status(key).unwrap();
            assert!(status.delivered);
            assert_eq!(status.offline, opened.is_ok());
            if opened.is_ok() {
                assert_eq!(out, CONTENT);
                out.clear();
                peer.open_file_offline(key, &mut out).unwrap();
                assert_eq!(out, CONTENT);
                out.clear();
                let previous = http.calls;
                assert_eq!(
                    peer.open_file(key, &mut http, Some(&mut Disconnected), &mut out),
                    Ok(Route::Offline)
                );
                assert_eq!(http.calls, previous);
                assert_eq!(out, CONTENT);
                access.live.set(false);
                assert_eq!(peer.open_file_offline(key, &mut out), Err(Error::Denied));
                assert_eq!(out, CONTENT);
            } else {
                assert!(out.is_empty());
            }
        }
    }
}

struct Pending<'a> {
    gate: &'a Access,
    writer: &'a Writer<'a>,
    revoke: bool,
    pushes: Vec<Vec<Item>>,
}

impl RelayHttp for Pending<'_> {
    fn post(&mut self, path: &str, body: &[u8], _: usize) -> Result<Reply> {
        let request = serde_json::from_slice::<serde_json::Value>(body).unwrap();
        if path == sync::PUSH {
            self.pushes
                .push(serde_json::from_value(request["items"].clone()).unwrap());
            return Err(Error::Transport);
        }
        assert_eq!(path, sync::PULL);
        if self.revoke {
            self.gate.allowed.set(false);
        }
        Ok(Reply {
            status: 200,
            body: serde_json::to_vec(&serde_json::json!({
                "group_id": self.writer.group_id(),
                "head": self.writer.head(),
                "head_seq": 0,
                "relay_time_ms": NOW,
                "changes": [],
            }))
            .unwrap(),
            ..Reply::default()
        })
    }
}

// spec[verify files.placement.by-kind]
// spec[verify crypto.sync.column-sealed]
#[test]
fn a_file_retry_never_sends_a_neighbor_or_an_edit_revoked_during_recovery() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let reader = Writer::new(&chain, &b).unwrap();
    let ads = [writer.advertise(), reader.advertise()];
    let source = Source::new(writer.reader());
    let cache = source.cache();
    let gate = Access::approved();
    let app = Client::new(&source.db, &cache, writer.reader(), &ads, &gate).unwrap();
    let origin = source.origin();
    let mut relay = Objects::default();
    let mut stage = || {
        let staged = app.stage_file(origin, &writer, &source.id, NOW).unwrap();
        let item = app
            .publish(origin, &writer, &staged.anchor, &mut relay)
            .unwrap();
        (staged, item)
    };
    let (first, one) = stage();
    let (second, two) = stage();
    assert_ne!(first.key, second.key);
    let mut http = Pending {
        gate: &gate,
        writer: &writer,
        revoke: false,
        pushes: vec![],
    };
    let later = app
        .send_file(origin, &writer, &second.anchor, &mut http, NOW)
        .unwrap();
    assert!(later.offline && !later.delivered);
    assert!(http.pushes.is_empty());
    http.revoke = true;
    assert_eq!(
        app.send_file(origin, &writer, &first.anchor, &mut http, NOW),
        Err(Error::Denied)
    );
    assert!(http.pushes.is_empty());
    assert!(matches!(
        app.retry_file(origin, &first.key),
        Err(Error::Denied)
    ));
    http.revoke = false;
    gate.allowed.set(true);
    for _ in 0..2 {
        let pending = app.retry_file(origin, &first.key).unwrap();
        assert_eq!(
            app.send_file(origin, &writer, &pending, &mut http, NOW),
            Err(Error::Transport)
        );
    }
    assert_eq!(http.pushes, [vec![one.clone()], vec![one.clone()]]);
    assert_eq!(source.db.pending_sealed(&writer, 2).unwrap(), [one, two]);
    assert_eq!(source.db.outbox_len().unwrap(), 0);
}

// spec[verify files.sync.only-vapor-files]
// spec[verify sync.sealed.companion-cutover]
#[test]
fn an_upload_lookup_survives_rotation_but_never_accepts_a_substituted_destination() {
    let (pair, a, b) = fixture::pair();
    let original = Writer::new(&pair, &a).unwrap();
    let other = Writer::new(&pair, &b).unwrap();
    let members = [original.advertise(), other.advertise()];
    let source = Source::new(original.reader());
    let origin = source.origin();
    let cache = source.cache();
    let gate = Access::approved();
    let before = Client::new(&source.db, &cache, original.reader(), &members, &gate).unwrap();
    assert!(matches!(
        before.stage_file(origin, &original, &source.id, NOW),
        Err(Error::Denied)
    ));
    assert!(before.pending().unwrap().is_empty());
    let cutoff = original
        .end_legacy(&members, fixture::clock(3), ServedAt(3))
        .unwrap();
    let writer = Writer::new(&cutoff, &a).unwrap();
    let reader = Writer::new(&cutoff, &b).unwrap();
    let ads = [writer.advertise(), reader.advertise()];
    source
        .db
        .pin_sealed_head(writer.reader(), Some(&original.head()))
        .unwrap();
    let app = Client::new(&source.db, &cache, writer.reader(), &ads, &gate).unwrap();
    let target = app.stage_file(origin, &writer, &source.id, NOW).unwrap();
    let rotated = writer.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let fresh = Writer::new(&rotated, &a).unwrap();
    let paired = Writer::new(&rotated, &b).unwrap();
    let ads = [fresh.advertise(), paired.advertise()];
    source
        .db
        .pin_sealed_head(fresh.reader(), Some(&writer.head()))
        .unwrap();
    assert!(matches!(
        app.retry_file(origin, &target.key),
        Err(Error::Denied)
    ));
    let current = Client::new(&source.db, &cache, fresh.reader(), &ads, &gate).unwrap();
    assert!(matches!(
        current.retry_file(origin, &target.key),
        Err(Error::Denied)
    ));
    let replacement = current
        .restage_for_writer(origin, &fresh, &target.anchor)
        .unwrap();
    assert!(current.retry_file(origin, &target.key).unwrap() == replacement);
    let second = current.stage_file(origin, &fresh, &source.id, NOW).unwrap();
    source
        .cache
        .execute(
            "UPDATE sealed_file_restage SET replacement=?1 WHERE prior=?2",
            [second.anchor.root, target.anchor.root],
        )
        .unwrap();
    assert!(matches!(
        current.retry_file(origin, &target.key),
        Err(Error::Changed)
    ));
}
