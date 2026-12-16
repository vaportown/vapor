// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
mod delivery;
use std::{cell::Cell, collections::BTreeMap};
use vapor_device::{Freeze, Hash, ServedAt};
use vapor_files::{
    FileKind, Way,
    library::Admission,
    manifest,
    sealed::{
        Generation, Object, PREVIEW_BLOCK, PairAuthority, Pairing, PreviewAuthority, PreviewBlock,
        PreviewKind, PreviewTicket, Previews, Upload,
    },
};
use vapor_store::{
    sealed::{Writer, fixture},
    sqlite_ffi::SqliteConn,
};

struct Gate {
    qualified: Cell<bool>,
    role: Role,
}
impl Policy for Gate {
    fn qualified(&self, _: &Reader<'_>) -> bool {
        self.qualified.get()
    }
    fn role(&self) -> Role {
        self.role
    }
    fn may_publish(&self, _: &FileId) -> bool {
        true
    }
    fn retirement_authorized(&self, _: &Anchor, _: i64) -> bool {
        self.qualified.get()
    }
}

#[derive(Default)]
struct Objects {
    bytes: BTreeMap<Digest, Object>,
    stop: bool,
    pending: bool,
    reads: usize,
    probes: usize,
}

impl ObjectTransport for Objects {
    fn missing(&mut self, hashes: &[Digest]) -> Result<Vec<Digest>> {
        self.probes += 1;
        Ok(hashes
            .iter()
            .copied()
            .filter(|h| !self.bytes.contains_key(h))
            .collect())
    }
    fn reserve(&mut self, _: &[Upload]) -> Result<()> {
        Ok(())
    }
    fn put(&mut self, hash: Digest, object: &Object) -> Result<()> {
        assert!(self.bytes.insert(hash, object.clone()).is_none());
        if self.stop {
            return Err(Error::Transport);
        }
        Ok(())
    }
    fn get(&mut self, hash: Digest, max: usize) -> Result<Object> {
        self.reads += 1;
        let o = self.bytes.get(&hash).ok_or(Error::Transport)?;
        assert!(o.bytes.len() <= max);
        Ok(o.clone())
    }
    fn commit(&mut self, a: &Anchor) -> Result<()> {
        assert!(self.bytes.contains_key(&a.root));
        if self.pending {
            return Err(Error::Transport);
        }
        Ok(())
    }
}

impl Readback for Objects {
    fn generation(&mut self, anchor: &Anchor) -> Result<Generation> {
        self.bytes
            .contains_key(&anchor.root)
            .then_some([7; 16])
            .ok_or(Error::Incomplete)
    }
    fn readback(
        &mut self,
        _: &Anchor,
        generation: Generation,
        hash: Digest,
        max: usize,
    ) -> Result<(Generation, Object)> {
        Ok((generation, self.get(hash, max)?))
    }
}

struct Paired<'a> {
    host: &'a Client<'a>,
    reference: &'a Reference,
    relay: &'a mut Objects,
}
impl Readback for Paired<'_> {
    fn generation(&mut self, anchor: &Anchor) -> Result<Generation> {
        self.relay.generation(anchor)
    }
    fn readback(
        &mut self,
        a: &Anchor,
        generation: Generation,
        hash: Digest,
        max: usize,
    ) -> Result<(Generation, Object)> {
        self.relay.readback(a, generation, hash, max)
    }
    fn confirm(&mut self, challenge: &CopyChallenge) -> Result<FullCopy> {
        self.host
            .confirm_copy(self.reference, challenge, self.relay)
    }
}

fn field(writer: &Writer<'_>) -> Field {
    Field {
        namespace: "personal".into(),
        table_name: "forum_post".into(),
        pk: "a".repeat(64),
        col_name: "attachment".into(),
        col_hlc: format!("00000000000100000-{}", writer.stamp_suffix()),
        blob_refs: vec![],
    }
}

fn bind(db: &VaporStore, reader: &Reader<'_>) {
    db.bind_sync_account("https://fixture.invalid/", "test")
        .unwrap();
    db.pin_sealed_head(reader, None).unwrap();
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn a_staged_attachment_survives_rotation_and_restart() {
    let (chain, a, b) = fixture::pair();
    let desktop = Writer::new(&chain, &a).unwrap();
    let phone = Writer::new(&chain, &b).unwrap();
    let ads = [desktop.advertise(), phone.advertise()];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.db");
    let cache_path = dir.path().join("cache.db");
    let db = VaporStore::open(&path, "desktop").unwrap();
    bind(&db, desktop.reader());
    let mut raw = SqliteConn::open_file(&path)
        .unwrap()
        .into_companion_connection();
    let library = Library::open(dir.path(), &mut raw, [5; 32]).unwrap();
    let bytes = b"synthetic attachment";
    let (meta, _) = library
        .ingest(
            &mut raw,
            bytes.as_slice(),
            Admission {
                kind: FileKind::Other,
                way: Way::Imported,
                mime: "application/octet-stream",
                name: "file.bin",
                actor: "person",
                host: "desktop",
                now: 1,
                holder: None,
                signed_in_page: false,
            },
            bytes.len() as u64,
        )
        .unwrap();
    let origin = Origin {
        library: &library,
        source: &raw,
    };
    let gate = Gate {
        qualified: Cell::new(true),
        role: Role::Desktop,
    };
    let target = field(&desktop);
    let mut relay = Objects {
        stop: true,
        ..Default::default()
    };
    let rotated = desktop.rotate(fixture::clock(3), ServedAt(3)).unwrap();
    let fresh = Writer::new(&rotated, &a).unwrap();
    let paired = Writer::new(&rotated, &b).unwrap();
    let members = [fresh.advertise(), paired.advertise()];
    let prior = {
        let local = SqliteConn::open_file(&cache_path)
            .unwrap()
            .into_companion_connection();
        let cache = Cache::open(dir.path(), &local).unwrap();
        let app = Client::new(&db, &cache, desktop.reader(), &ads, &gate).unwrap();
        let old = app.prepare(origin, &meta.id, &target).unwrap();
        assert_eq!(
            app.publish(origin, &desktop, &old, &mut relay),
            Err(Error::Transport)
        );
        db.pin_sealed_head(fresh.reader(), Some(&desktop.head()))
            .unwrap();
        assert!(matches!(app.pending(), Err(Error::Denied)));
        old
    };
    let local = SqliteConn::open_file(&cache_path)
        .unwrap()
        .into_companion_connection();
    let cache = Cache::open(dir.path(), &local).unwrap();
    let app = Client::new(&db, &cache, fresh.reader(), &members, &gate).unwrap();
    assert!(app.pending().unwrap() == [prior]);
    assert_eq!(
        app.publish(origin, &fresh, &prior, &mut relay),
        Err(Error::Denied)
    );
    let other = Client::new(&db, &cache, paired.reader(), &members, &gate).unwrap();
    assert!(other.restage(origin, &prior).is_err());
    gate.qualified.set(false);
    assert!(matches!(app.restage(origin, &prior), Err(Error::Denied)));
    gate.qualified.set(true);

    let saved = relay.bytes.keys().next().copied().unwrap();
    let prior_block = dir
        .path()
        .join("sealed-files")
        .join(hex(prior.transfer))
        .join(hex(saved));
    let (_, file) = library.read(&meta).unwrap();
    let withheld = dir.path().join("offline");
    std::fs::rename(&file, &withheld).unwrap();
    assert!(matches!(app.restage(origin, &prior), Err(Error::Storage)));
    assert!(app.pending().unwrap() == [prior]);
    std::fs::rename(&withheld, &file).unwrap();
    let change_block = |id: &str| {
        raw.execute(
            "UPDATE file_manifest SET metadata=json_set(metadata,'$.blocks[0]',?1) WHERE id=?2",
            [id, meta.id.as_str()],
        )
        .unwrap();
    };
    change_block(&format!("b_{}", "0".repeat(32)));
    assert!(matches!(app.restage(origin, &prior), Err(Error::Denied)));
    change_block(&meta.blocks[0]);
    local
        .execute_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON sealed_file_restage
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(matches!(app.restage(origin, &prior), Err(Error::Storage)));
    assert!(app.pending().unwrap() == [prior]);
    let count = || {
        local
            .query_row("SELECT count(*) FROM sealed_file_transfer", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 1);
    assert_eq!(
        std::fs::read(&prior_block).unwrap(),
        relay.bytes[&saved].bytes
    );
    local.execute_batch("DROP TRIGGER interrupt").unwrap();

    let next = app.restage(origin, &prior).unwrap();
    assert!(next.epoch == app.epoch);
    assert_ne!(next.transfer, prior.transfer);
    assert_ne!(next.root, prior.root);
    assert_eq!(relay.bytes.len(), 1);
    assert!(app.pending_after(None).unwrap() == [next]);
    assert!(app.pending_after(Some(next.root)).unwrap().is_empty());
    assert!(app.restage(origin, &prior).unwrap() == next);
    assert!(matches!(app.restage(origin, &next), Err(Error::Denied)));
    assert_eq!(count(), 2);
    assert_eq!(
        std::fs::read(&prior_block).unwrap(),
        relay.bytes[&saved].bytes
    );
    relay.stop = false;
    relay.pending = true;
    assert_eq!(
        app.publish(origin, &fresh, &next, &mut relay),
        Err(Error::Transport)
    );
    assert!(db.pending_sealed(&fresh, 5).unwrap().is_empty());
    assert_eq!(relay.bytes.len(), 4);
    assert!(!relay.bytes.contains_key(&prior.root));
    assert!(app.restage(origin, &prior).unwrap() == next);
    relay.pending = false;

    // Interrupt after the journal commits but before the local receipt.
    local
        .execute_batch(
            "CREATE TEMP TRIGGER interrupt BEFORE UPDATE OF linked ON sealed_file_target
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert_eq!(
        app.publish(origin, &fresh, &next, &mut relay),
        Err(Error::Storage)
    );
    assert!(app.pending().unwrap() == [next]);
    assert!(matches!(app.restage(origin, &prior), Err(Error::Changed)));
    local.execute_batch("DROP TRIGGER interrupt").unwrap();
    let item = app.publish(origin, &fresh, &next, &mut relay).unwrap();
    assert_eq!(item.field.col_hlc, target.col_hlc);
    assert_eq!(item.field.blob_refs, [hex(next.root)]);
    assert_eq!(db.pending_sealed(&fresh, 5).unwrap(), [item]);
    assert!(app.pending().unwrap().is_empty());
    let resolved = app.resolve(&target).unwrap();
    assert!(app.metadata(&resolved).unwrap().same_transfer(&meta));
    let mut out = Vec::new();
    app.open(&resolved, &mut Objects::default(), &mut out)
        .unwrap();
    assert_eq!(out, bytes);
}

// spec[verify files.sync.encrypted-blocks+2]
// spec[verify crypto.sync.column-sealed]
#[test]
fn a_signed_attachment_requires_an_exact_review_and_a_different_writer_after_rotation() {
    signed_attachment(HeadChange::Rotate);
}

// spec[verify crypto.sync.column-sealed]
#[test]
fn enrollment_without_rotation_allows_only_reviewed_attachment_reissue() {
    signed_attachment(HeadChange::Enroll);
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn an_exact_signed_echo_repairs_an_interrupted_attachment_receipt_after_rotation() {
    signed_attachment(HeadChange::LostReceipt);
}

enum HeadChange {
    Rotate,
    Enroll,
    LostReceipt,
}

fn signed_attachment(change: HeadChange) {
    let (chain, a, b) = fixture::cutover_pair();
    let author = Writer::new(&chain, &a).unwrap();
    let ads = [
        author.advertise(),
        Writer::new(&chain, &b).unwrap().advertise(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.db");
    let db = VaporStore::open(&path, "desktop").unwrap();
    bind(&db, author.reader());
    let mut raw = SqliteConn::open_file(&path)
        .unwrap()
        .into_companion_connection();
    let local = SqliteConn::open_in_memory()
        .unwrap()
        .into_companion_connection();
    let cache = Cache::open(dir.path(), &local).unwrap();
    let library = Library::open(dir.path(), &mut raw, [5; 32]).unwrap();
    let bytes = b"pending signed attachment";
    let (meta, _) = library
        .ingest(
            &mut raw,
            bytes.as_slice(),
            Admission {
                kind: FileKind::Other,
                way: Way::Imported,
                mime: "application/octet-stream",
                name: "file.bin",
                actor: "person",
                host: "desktop",
                now: 1,
                holder: None,
                signed_in_page: false,
            },
            bytes.len() as u64,
        )
        .unwrap();
    let origin = Origin {
        library: &library,
        source: &raw,
    };
    let gate = Gate {
        qualified: Cell::new(true),
        role: Role::Desktop,
    };
    let before = Client::new(&db, &cache, author.reader(), &ads, &gate).unwrap();
    let target = field(&author);
    let mut sibling = target.clone();
    sibling.pk = "e".repeat(64);
    let mut old_graph = Objects::default();
    let old = before.prepare(origin, &meta.id, &target).unwrap();
    if matches!(change, HeadChange::LostReceipt) {
        local
            .execute_batch(
                "CREATE TEMP TRIGGER interrupt BEFORE UPDATE OF linked ON sealed_file_target
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
            )
            .unwrap();
        assert_eq!(
            before.publish(origin, &author, &old, &mut old_graph),
            Err(Error::Storage)
        );
        local.execute_batch("DROP TRIGGER interrupt").unwrap();
        let item = db.pending_sealed(&author, 5).unwrap().pop().unwrap();
        let unsigned = before.prepare(origin, &meta.id, &target).unwrap();
        let next = author.rotate(fixture::clock(4), ServedAt(4)).unwrap();
        let same = Writer::new(&next, &a).unwrap();
        db.pin_sealed_head(same.reader(), Some(&author.head()))
            .unwrap();
        let members = [
            same.advertise(),
            Writer::new(&next, &b).unwrap().advertise(),
        ];
        let app = Client::new(&db, &cache, same.reader(), &members, &gate).unwrap();
        db.receive_sealed(same.reader(), &[(1, item.clone())], 23, 23)
            .unwrap();
        assert!(db.pending_sealed(&same, 5).unwrap().is_empty());
        let mut offline = Objects::default();
        gate.qualified.set(false);
        assert_eq!(app.reconcile_receipt(&old), Err(Error::Denied));
        gate.qualified.set(true);
        local
            .execute_batch(
                "SAVEPOINT damage;
             UPDATE sealed_file_target SET ciphertext=zeroblob(length(ciphertext));",
            )
            .unwrap();
        assert!(app.reconcile_receipt(&old).is_err());
        local
            .execute_batch("ROLLBACK TO damage; RELEASE damage")
            .unwrap();
        assert_eq!(app.reconcile_receipt(&unsigned), Ok(None));
        assert!(app.publish(origin, &same, &unsigned, &mut offline).is_err());
        assert_eq!(app.pending().unwrap().len(), 2);
        assert_eq!(
            app.publish(origin, &same, &old, &mut offline),
            Ok(item.clone())
        );
        assert_eq!(app.reconcile_receipt(&old), Ok(Some(item)));
        assert!(app.pending().unwrap() == [unsigned]);
        assert_eq!(
            (offline.probes, offline.reads, offline.bytes.len()),
            (0, 0, 0)
        );
        assert!(db.pending_sealed(&same, 5).unwrap().is_empty());
        return;
    }
    let original = before
        .publish(origin, &author, &old, &mut old_graph)
        .unwrap();
    let second = before.prepare(origin, &meta.id, &sibling).unwrap();
    let echoed = before
        .publish(origin, &author, &second, &mut old_graph)
        .unwrap();
    if matches!(change, HeadChange::Enroll) {
        use vapor_device::{Cap, HostId, JoinVia};
        use vapor_store::sealed::DeviceKeys;
        let c = DeviceKeys::from_seeds(&[7; 32], &[8; 32]).unwrap();
        let next = author
            .enroll(
                c.participant(
                    HostId::parse("host_33333333333333333333333333333333").unwrap(),
                    vec![Cap::FullReplica],
                ),
                JoinVia::Qr,
                Hash::of(b"join"),
                fixture::clock(4),
                ServedAt(4),
            )
            .unwrap();
        let fresh = Writer::new(&next, &b).unwrap();
        let same = Writer::new(&next, &a).unwrap();
        db.pin_sealed_head(fresh.reader(), Some(&author.head()))
            .unwrap();
        let members = [
            same.advertise(),
            fresh.advertise(),
            Writer::new(&next, &c).unwrap().advertise(),
        ];
        let app = Client::new(&db, &cache, fresh.reader(), &members, &gate).unwrap();
        let approved = app.resolve(&target).unwrap();
        assert_ne!(same.head(), author.head());
        assert_eq!(same.key_epoch(), author.key_epoch());
        assert!(db.pending_sealed(&same, 40).is_err());
        assert_eq!(
            db.sealed_reissue_source(&fresh, &original.hash()).unwrap(),
            original
        );
        assert!(matches!(app.restage(origin, &old), Err(Error::Denied)));
        let stamp = db.sealed_next_stamp(&fresh, 20).unwrap();
        let copy = app
            .prepare_reissue(origin, &fresh, &approved, &stamp)
            .unwrap();
        assert!(copy.epoch == old.epoch && copy.transfer != old.transfer && copy.root != old.root);
        let sent = app.publish(origin, &fresh, &copy, &mut old_graph).unwrap();
        assert_eq!(sent.author, fresh.author());
        assert_eq!(sent.field.blob_refs, [hex(copy.root)]);
        assert_eq!(db.pending_sealed(&fresh, 5).unwrap(), [sent]);
        return;
    }
    let next = author.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let fresh = Writer::new(&next, &b).unwrap();
    let same = Writer::new(&next, &a).unwrap();
    db.pin_sealed_head(fresh.reader(), Some(&author.head()))
        .unwrap();
    let members = [same.advertise(), fresh.advertise()];
    let app = Client::new(&db, &cache, fresh.reader(), &members, &gate).unwrap();
    let stalled = Client::new(&db, &cache, same.reader(), &members, &gate).unwrap();
    let approved = app.resolve(&target).unwrap();
    let later = app.resolve(&sibling).unwrap();
    assert!(app.restage(origin, &old).is_err());
    let stamp = db.sealed_next_stamp(&fresh, 20).unwrap();
    assert!(
        stalled
            .prepare_reissue(
                origin,
                &same,
                &approved,
                &db.sealed_next_stamp(&same, 20).unwrap()
            )
            .is_err()
    );
    assert!(
        app.prepare_reissue(origin, &fresh, &approved, &target.col_hlc)
            .is_err()
    );
    let wrong = Reference {
        anchor: second,
        item: original.clone(),
    };
    assert!(app.prepare_reissue(origin, &fresh, &wrong, &stamp).is_err());
    let copy = app
        .prepare_reissue(origin, &fresh, &approved, &stamp)
        .unwrap();
    assert!(
        copy == app
            .prepare_reissue(origin, &fresh, &approved, &stamp)
            .unwrap()
    );
    assert!(copy.epoch == app.epoch);
    assert_ne!(old.root, copy.root);
    assert_ne!(old.transfer, copy.transfer);
    let withheld = dir.path().join("offline");
    let (_, file) = library.read(&meta).unwrap();
    std::fs::rename(&file, &withheld).unwrap();
    let mut relay = Objects::default();
    assert!(app.publish(origin, &fresh, &copy, &mut relay).is_err());
    assert_eq!(relay.probes, 0);
    std::fs::rename(&withheld, &file).unwrap();
    relay.pending = true;
    assert_eq!(
        app.publish(origin, &fresh, &copy, &mut relay),
        Err(Error::Transport)
    );
    assert!(db.pending_sealed(&fresh, 5).unwrap().is_empty());
    assert!(
        relay
            .bytes
            .keys()
            .all(|hash| !old_graph.bytes.contains_key(hash))
    );
    relay.pending = false;
    local
        .execute_batch(
            "CREATE TEMP TRIGGER interrupted BEFORE UPDATE OF linked ON sealed_file_target
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert_eq!(
        app.publish(origin, &fresh, &copy, &mut relay),
        Err(Error::Storage)
    );
    assert!(app.pending().unwrap() == [copy]);
    local.execute_batch("DROP TRIGGER interrupted").unwrap();
    let resolved = app.resolve(&target).unwrap();
    assert!(resolved.anchor() == &copy);
    assert!(app.metadata(&resolved).unwrap().same_transfer(&meta));
    // Another edit can win before the interrupted receipt is recovered.
    let mut replacement = target.clone();
    replacement.col_hlc = db.sealed_next_stamp(&fresh, 21).unwrap();
    let newest = app.prepare(origin, &meta.id, &replacement).unwrap();
    let winner = app.publish(origin, &fresh, &newest, &mut relay).unwrap();
    let mut offline = Objects::default();
    let sent = app.publish(origin, &fresh, &copy, &mut offline).unwrap();
    assert_eq!(offline.probes, 0);
    assert_eq!(offline.reads, 0);
    assert_eq!(sent.field.blob_refs, [hex(copy.root)]);
    assert_eq!(sent.field.col_hlc, stamp);
    assert_eq!(sent.ictr, 1);
    assert!(app.pending().unwrap().is_empty());
    assert_eq!(
        db.pending_sealed(&fresh, 5).unwrap(),
        [sent.clone(), winner.clone()]
    );
    assert_eq!(
        db.sealed_recovery(fresh.reader(), &author.author(), 0, 5)
            .unwrap(),
        [original.clone(), echoed.clone()]
    );
    assert!(author.reader().open(&sent).is_err());
    // A restored cache has the signed original but no local upload target.
    let peer = tempfile::tempdir().unwrap();
    let peer_sql = SqliteConn::open_in_memory()
        .unwrap()
        .into_companion_connection();
    let peer_cache = Cache::open(peer.path(), &peer_sql).unwrap();
    let restored = Client::new(&db, &peer_cache, fresh.reader(), &members, &gate).unwrap();
    restored.fetch(&later, &mut old_graph).unwrap();
    let staged = restored
        .prepare_reissue(
            origin,
            &fresh,
            &later,
            &db.sealed_next_stamp(&fresh, 22).unwrap(),
        )
        .unwrap();
    db.receive_sealed(fresh.reader(), &[(1, sent), (2, winner.clone())], 23, 23)
        .unwrap();
    let third = fresh.rotate(fixture::clock(5), ServedAt(5)).unwrap();
    let active = Writer::new(&third, &b).unwrap();
    db.pin_sealed_head(active.reader(), Some(&fresh.head()))
        .unwrap();
    let members = [
        active.advertise(),
        Writer::new(&third, &a).unwrap().advertise(),
    ];
    let restored = Client::new(&db, &peer_cache, active.reader(), &members, &gate).unwrap();
    assert!(restored.pending().unwrap() == [staged]);
    assert!(matches!(
        restored.restage(origin, &staged),
        Err(Error::Denied)
    ));
    assert!(
        restored
            .restage_for_writer(origin, &fresh, &staged)
            .is_err()
    );
    let current = restored
        .restage_for_writer(origin, &active, &staged)
        .unwrap();
    assert_ne!(current.root, staged.root);
    assert!(restored.pending().unwrap() == [current]);
    db.receive_sealed(active.reader(), &[(3, original), (4, echoed)], 24, 24)
        .unwrap();
    assert!(
        restored
            .publish(origin, &active, &current, &mut offline)
            .is_err()
    );
    assert_eq!(offline.probes, 0);
    assert_eq!(
        db.sealed_winner(active.reader(), &target).unwrap(),
        Some(winner)
    );
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn desktop_and_phone_use_a_verified_field_and_survive_lost_replies() {
    let (chain, first, second) = fixture::pair();
    let desktop = Writer::new(&chain, &first).unwrap();
    let phone = Writer::new(&chain, &second).unwrap();
    let capability = [desktop.advertise(), phone.advertise()];
    let host = tempfile::tempdir().unwrap();
    let path = host.path().join("source.db");
    let source = VaporStore::open(&path, "desktop").unwrap();
    bind(&source, desktop.reader());
    let mut manifest = SqliteConn::open_file(&path)
        .unwrap()
        .into_companion_connection();
    let library = Library::open(host.path(), &mut manifest, [5; 32]).unwrap();
    let data = b"synthetic attachment";
    let (meta, _) = library
        .ingest(
            &mut manifest,
            data.as_slice(),
            Admission {
                kind: FileKind::Other,
                way: Way::Imported,
                mime: "application/octet-stream",
                name: "example.bin",
                actor: "person",
                host: "desktop",
                now: 1,
                holder: None,
                signed_in_page: false,
            },
            data.len() as u64,
        )
        .unwrap();
    let origin = Origin {
        library: &library,
        source: &manifest,
    };
    let gate = Gate {
        qualified: Cell::new(true),
        role: Role::Desktop,
    };
    let local = SqliteConn::open_in_memory()
        .unwrap()
        .into_companion_connection();
    let cache = Cache::open(host.path(), &local).unwrap();
    assert!(Client::new(&source, &cache, desktop.reader(), &capability[..1], &gate).is_err());
    let publisher = Client::new(&source, &cache, desktop.reader(), &capability, &gate).unwrap();
    let target = field(&desktop);
    let anchor = publisher.prepare(origin, &meta.id, &target).unwrap();
    let mut relay = Objects {
        stop: true,
        ..Default::default()
    };
    assert!(matches!(
        publisher.publish(origin, &desktop, &anchor, &mut relay),
        Err(Error::Transport)
    ));
    assert!(source.pending_sealed(&desktop, 5).unwrap().is_empty());
    relay.stop = false;
    relay.pending = true;
    assert!(
        publisher
            .publish(origin, &desktop, &anchor, &mut relay)
            .is_err()
    );
    assert!(publisher.pending().unwrap() == [anchor]);
    relay.pending = false;
    let sent = publisher
        .publish(origin, &desktop, &anchor, &mut relay)
        .unwrap();
    assert_eq!(sent.field.blob_refs, [hex(anchor.root)]);
    assert!(publisher.pending().unwrap().is_empty());
    assert_eq!(relay.bytes.len(), 3);
    assert_eq!(
        source.pending_sealed(&desktop, 5).unwrap(),
        std::slice::from_ref(&sent)
    );
    assert_eq!(source.outbox_len().unwrap(), 0);
    let peer = tempfile::tempdir().unwrap();
    let account = VaporStore::open_in_memory("phone").unwrap();
    bind(&account, phone.reader());
    let local2 = SqliteConn::open_in_memory()
        .unwrap()
        .into_companion_connection();
    let second_cache = Cache::open(peer.path(), &local2).unwrap();
    let phone_gate = Gate {
        qualified: Cell::new(true),
        role: Role::Phone,
    };
    let client = Client::new(
        &account,
        &second_cache,
        phone.reader(),
        &capability,
        &phone_gate,
    )
    .unwrap();
    assert!(client.resolve(&target).is_err());
    account
        .receive_sealed(phone.reader(), &[(1, sent)], 100, 100)
        .unwrap();
    let verified = client.resolve(&target).unwrap();
    assert_eq!(client.status(&verified).unwrap(), CacheState::Remote);
    let mut received = Vec::new();
    client.open(&verified, &mut relay, &mut received).unwrap();
    assert_eq!(received, data);
    assert_eq!(client.metadata(&verified).unwrap().id, meta.id);
    let block = relay
        .bytes
        .iter()
        .find(|(_, obj)| obj.refs.is_empty())
        .unwrap()
        .0;
    let file = peer
        .path()
        .join("sealed-files")
        .join(hex(anchor.transfer))
        .join(hex(*block));
    std::fs::rename(&file, peer.path().join("missing")).unwrap();
    let before = relay.reads;
    let mut offline = Objects::default();
    assert_eq!(
        client.pin(&verified, true, &mut offline),
        Err(Error::Transport)
    );
    assert_eq!(client.status(&verified), Err(Error::Incomplete));
    client.pin(&verified, true, &mut relay).unwrap();
    assert_eq!(relay.reads, before + 1);
    std::fs::rename(&file, peer.path().join("missing-again")).unwrap();
    let mut repaired = vec![];
    client.open(&verified, &mut relay, &mut repaired).unwrap();
    assert_eq!(repaired, data);
    assert_eq!(relay.reads, before + 2);
    assert_eq!(
        client.status(&verified).unwrap(),
        CacheState::Ready { pinned: true }
    );
    let reads = relay.reads;
    client.open(&verified, &mut relay, std::io::sink()).unwrap();
    assert_eq!(relay.reads, reads);
    let retained = publisher.resolve(&target).unwrap();
    let mut next = field(&desktop);
    next.pk = "b".repeat(64);
    let staged = publisher.prepare(origin, &meta.id, &next).unwrap();
    let set_block =
        |id: &str| {
            manifest.execute(
            "UPDATE file_manifest SET metadata=json_set(metadata,'$.blocks[0]',?1) WHERE id=?2",
            [id, meta.id.as_str()],
        ).unwrap();
        };
    set_block(&format!("b_{}", "0".repeat(32)));
    let mut rejected = Objects::default();
    assert_eq!(
        publisher.publish(origin, &desktop, &staged, &mut rejected),
        Err(Error::Denied)
    );
    assert!(rejected.bytes.is_empty());
    set_block(&meta.blocks[0]);
    let mut paired = Paired {
        host: &publisher,
        reference: &retained,
        relay: &mut relay,
    };
    assert_eq!(client.evict(&verified, &mut paired), Err(Error::Denied));
    client.pin(&verified, false, paired.relay).unwrap();
    gate.qualified.set(false);
    assert_eq!(client.evict(&verified, &mut paired), Err(Error::Denied));
    gate.qualified.set(true);
    client.evict(&verified, &mut paired).unwrap();
    assert_eq!(client.status(&verified).unwrap(), CacheState::Evicted);
    assert_eq!(client.metadata(&verified).unwrap().id, meta.id);
    client.open(&verified, &mut relay, std::io::sink()).unwrap();
    phone_gate.qualified.set(false);
    let mut revoked = Vec::new();
    assert_eq!(
        client.open(&verified, &mut relay, &mut revoked),
        Err(Error::Denied)
    );
    assert!(revoked.is_empty());
    phone_gate.qualified.set(true);

    let rotated = desktop.rotate(fixture::clock(3), ServedAt(3)).unwrap();
    let fresh_desktop = Writer::new(&rotated, &first).unwrap();
    let fresh_phone = Writer::new(&rotated, &second).unwrap();
    account
        .pin_sealed_head(fresh_phone.reader(), Some(&phone.head()))
        .unwrap();
    assert_eq!(
        client.open(&verified, &mut relay, &mut revoked),
        Err(Error::Denied)
    );
    assert!(revoked.is_empty());
    assert!(
        Client::new(
            &account,
            &second_cache,
            fresh_phone.reader(),
            &capability,
            &phone_gate
        )
        .is_err()
    );
    let current = [fresh_desktop.advertise(), fresh_phone.advertise()];
    let client = Client::new(
        &account,
        &second_cache,
        fresh_phone.reader(),
        &current,
        &phone_gate,
    )
    .unwrap();
    let verified = client.resolve(&target).unwrap();
    assert_ne!(
        verified.anchor().epoch.epoch,
        fresh_phone.reader().group_and_epoch().1
    );
    let mut historical = Vec::new();
    client.open(&verified, &mut relay, &mut historical).unwrap();
    assert_eq!(historical, data);

    let later = format!("{:013}0000-{}", 20, desktop.stamp_suffix());
    let cycle = manifest::trash(
        &mut manifest,
        &meta.id,
        manifest::TrashBy::Person {
            actor: "person",
            host: "desktop",
        },
        2,
    )
    .unwrap()
    .cycle;
    assert!(
        publisher
            .queue_retirement(&desktop, &retained, cycle, &later)
            .is_err()
    );
    assert_eq!(source.pending_sealed(&desktop, 5).unwrap().len(), 1);
    let row = manifest::get(&manifest, &meta.id).unwrap().unwrap();
    let notice = manifest::PurgeNotice::for_file(&row).unwrap();
    manifest.execute("INSERT INTO notifications(id,key,kind,origin,signal,urgency,title,body,refs,
        state,count,round,opened,updated,changed) VALUES('n',?1,'report','detected','files.purge.notice',
        'normal',?2,?3,'[]','open',1,0,3000,3000,3000)",[notice.key,notice.title,notice.body]).unwrap();
    assert!(manifest::record_notice(&mut manifest, &meta.id, cycle, "n").unwrap());
    assert!(manifest::purge_due(&mut manifest, &meta.id, cycle, 31 * 86400).unwrap());
    assert!(
        publisher
            .queue_retirement(&desktop, &retained, cycle + 1, &later)
            .is_err()
    );
    let removed = publisher
        .queue_retirement(&desktop, &retained, cycle, &later)
        .unwrap();
    assert!(removed.field.blob_refs.is_empty());
    assert_eq!(
        publisher.retirement(&target).unwrap().witness,
        removed.hash()
    );
    account
        .receive_sealed(fresh_phone.reader(), &[(2, removed)], 100, 100)
        .unwrap();
    assert_eq!(
        client.open(&verified, &mut relay, &mut revoked),
        Err(Error::Denied)
    );
    assert!(client.resolve(&target).is_err());
    assert!(revoked.is_empty());
    assert_eq!(relay.bytes.len(), 3);
    let mut other = target.clone();
    other.pk = "b".repeat(64);
    other.col_hlc = format!("{:013}0000-{}", 30, desktop.stamp_suffix());
    let misdirected = serde_json::to_vec(&serde_json::json!({
        "kind":"retired-v1","anchor":anchor,"prior":retained.item.hash(),"cycle":cycle
    }))
    .unwrap();
    source
        .queue_sealed_field(&desktop, other.clone(), &misdirected)
        .unwrap();
    assert!(publisher.retirement(&other).is_err());
    // The prior value changed while the signed removal was in flight.
    let mut concurrent = retained.field().clone();
    concurrent.col_hlc = format!("{:013}0000-{}", 15, phone.stamp_suffix());
    let original = desktop.reader().open(&retained.item).unwrap();
    let late = phone
        .seal(concurrent, &original, 1, &"0".repeat(64))
        .unwrap();
    source
        .receive_sealed(desktop.reader(), &[(1, late)], 100, 100)
        .unwrap();
    assert!(publisher.retirement(&target).is_err());
    let cut = Freeze {
        device: second.device(),
        ictr: 0,
        ihash: Hash::EMPTY,
    };
    let after = fresh_desktop
        .remove(second.device(), vec![cut], fixture::clock(4), ServedAt(4))
        .unwrap();
    assert!(Reader::new(&after, &second).is_err());
    let remaining = Reader::new(&after, &first).unwrap();
    account
        .pin_sealed_head(&remaining, Some(&fresh_phone.head()))
        .unwrap();
    assert!(matches!(client.pending(), Err(Error::Denied)));
}

struct Link {
    host: Previews,
    key: [u8; 32],
    allowed: Cell<bool>,
    now: u64,
    fetched: usize,
}
impl PairAuthority for Link {
    fn paired_key(&self, _: &Pairing) -> Option<&Digest> {
        Some(&self.key)
    }
}
impl PreviewAuthority for Link {
    fn permitted(&self, _: &Pairing, _: &std::path::Path) -> bool {
        self.allowed.get()
    }
}
impl PreviewTransport for Link {
    fn now(&self) -> u64 {
        self.now
    }
    fn validate(&mut self, ticket: &PreviewTicket) -> Result<()> {
        let mut host = std::mem::take(&mut self.host);
        let result = host.validate(self, ticket, self.now);
        self.host = host;
        result
    }
    fn range(&mut self, ticket: &PreviewTicket, index: usize) -> Result<PreviewBlock> {
        self.fetched += 1;
        let mut host = std::mem::take(&mut self.host);
        let result = host.range(self, ticket, index, self.now);
        self.host = host;
        result
    }
}

// spec[verify files.preview.range-encrypted]
#[test]
fn paired_preview_crosses_a_block_and_checks_host_even_on_a_cache_hit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("note.txt");
    let data = b"example\n".repeat(PREVIEW_BLOCK / 8 + 1);
    std::fs::write(&path, &data).unwrap();
    let new_link = || Link {
        host: Previews::default(),
        key: [8; 32],
        allowed: Cell::new(true),
        now: 20,
        fetched: 0,
    };
    let viewer = new_link();
    let mut link = new_link();
    let pair = Pairing {
        host: [1; 32],
        peer: [2; 32],
        session: [3; 32],
    };
    let mut host = Previews::default();
    let ticket = host
        .mint(&link, pair, &path, PreviewKind::Text, 20)
        .unwrap();
    link.host = host;
    let mut reader = PreviewReader::new(&pair, ticket).unwrap();
    reader.prefetch(&viewer, &mut link).unwrap();
    let offset = PREVIEW_BLOCK - 3;
    let bytes = reader
        .read_preview_range(&viewer, &mut link, offset as u64, 7)
        .unwrap();
    assert_eq!(&*bytes, &data[offset..offset + 7]);
    assert_eq!(link.fetched, 2);
    assert!(
        reader
            .read_preview_range(&viewer, &mut link, u64::MAX, 3)
            .is_err()
    );
    link.allowed.set(false);
    assert!(matches!(
        reader.read_preview_range(&viewer, &mut link, 0, 1),
        Err(Error::Denied)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
