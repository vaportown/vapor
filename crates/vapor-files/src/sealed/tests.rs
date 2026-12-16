// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::{
    FileKind, Way,
    library::{Admission, Library},
};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::cell::Cell;
use std::collections::BTreeMap;
use vapor_store::sqlite_ffi::open_raw_for_tests;

struct Member {
    epoch: Epoch,
    key: [u8; 32],
    active: Cell<bool>,
    allowed: Cell<bool>,
    phone: bool,
    previous: Option<Anchor>,
    replica: Option<Digest>,
}

impl Default for Member {
    fn default() -> Self {
        Self {
            epoch: Epoch {
                group: [1; 32],
                epoch: [2; 32],
            },
            key: [3; 32],
            active: Cell::new(true),
            allowed: Cell::new(true),
            phone: false,
            previous: None,
            replica: None,
        }
    }
}
impl Authority for Member {
    fn current(&self) -> Option<(Epoch, &[u8; 32])> {
        self.active.get().then_some((self.epoch, &self.key))
    }
    fn historical(&self, anchor: &Anchor) -> Option<&Digest> {
        (self.previous == Some(*anchor)).then_some(&[3; 32])
    }
}
impl ReplicaAuthority for Member {
    fn role(&self) -> Role {
        if self.phone {
            Role::Phone
        } else {
            Role::Desktop
        }
    }
    fn trusted_full_replica(&self, _: &Anchor, signer: &Digest) -> bool {
        self.replica == Some(*signer)
    }
}

struct Probe<'a> {
    relay: &'a Relay,
    wrong_generation: Option<Digest>,
    signer: Option<&'a Ed25519KeyPair>,
    stale: Option<FullCopy>,
}
impl<'a> Probe<'a> {
    fn new(relay: &'a Relay) -> Self {
        Self {
            relay,
            wrong_generation: None,
            signer: None,
            stale: None,
        }
    }
}
impl Readback for Probe<'_> {
    fn generation(&mut self, _: &Anchor) -> Result<Generation> {
        Ok([1; 16])
    }
    fn readback(
        &mut self,
        _: &Anchor,
        generation: Generation,
        hash: Digest,
        _: usize,
    ) -> Result<(Generation, Object)> {
        let generation = if self.wrong_generation == Some(hash) {
            [2; 16]
        } else {
            generation
        };
        Ok((
            generation,
            self.relay
                .objects
                .get(&hash)
                .ok_or(Error::Transport)?
                .clone(),
        ))
    }
    fn confirm(&mut self, challenge: &CopyChallenge) -> Result<FullCopy> {
        if let Some(stale) = self.stale {
            return Ok(stale);
        }
        let signer = self.signer.ok_or(Error::Denied)?;
        let answer = FullCopy {
            signer: signer.public_key().as_ref().try_into().unwrap(),
            signature: signer
                .sign(&challenge.message())
                .as_ref()
                .try_into()
                .unwrap(),
        };
        self.stale = Some(answer);
        Ok(answer)
    }
}
impl PublishAuthority for Member {
    fn may_publish(&self, _: &FileId) -> bool {
        self.allowed.get()
    }
}

#[derive(Default)]
struct Relay {
    objects: BTreeMap<Digest, Object>,
    writes: usize,
    reads: usize,
    stop_after: Option<usize>,
    max_probe: usize,
    reservations: Vec<usize>,
    published: Option<Anchor>,
}
impl ObjectTransport for Relay {
    fn missing(&mut self, hashes: &[Digest]) -> Result<Vec<Digest>> {
        assert!(hashes.len() <= MAX_REFS);
        self.max_probe = self.max_probe.max(hashes.len());
        Ok(hashes
            .iter()
            .filter(|hash| !self.objects.contains_key(*hash))
            .copied()
            .collect())
    }
    fn reserve(&mut self, items: &[Upload]) -> Result<()> {
        assert!((1..=MAX_REFS).contains(&items.len()));
        assert!(items.iter().all(|item| {
            !self.objects.contains_key(&item.hash)
                && (crypto::OVERHEAD..=SYNC_BLOCK + crypto::OVERHEAD).contains(&item.bytes)
                && item.refs.len() <= MAX_REFS
                && item.refs.windows(2).all(|pair| pair[0] < pair[1])
        }));
        self.reservations.push(items.len());
        Ok(())
    }
    fn put(&mut self, hash: Digest, object: &Object) -> Result<()> {
        if self.stop_after == Some(self.writes) {
            return Err(Error::Transport);
        }
        assert_eq!(hash, object.digest());
        assert!(object.refs.len() <= MAX_REFS);
        assert!(object.refs.windows(2).all(|w| w[0] < w[1]));
        if !object.refs.is_empty() {
            assert!(!object.bytes.windows(11).any(|w| w == b"private.bin"));
        }
        assert!(
            object
                .refs
                .iter()
                .all(|child| self.objects.contains_key(child))
        );
        assert!(self.objects.insert(hash, object.clone()).is_none());
        self.writes += 1;
        Ok(())
    }
    fn get(&mut self, hash: Digest, max_bytes: usize) -> Result<Object> {
        if self.stop_after == Some(self.reads) {
            return Err(Error::Transport);
        }
        let obj = self.objects.get(&hash).ok_or(Error::Transport)?;
        assert!(obj.bytes.len() <= max_bytes);
        self.reads += 1;
        Ok(obj.clone())
    }
    fn commit(&mut self, anchor: &Anchor) -> Result<()> {
        assert!(self.objects.contains_key(&anchor.root));
        self.published = Some(*anchor);
        Ok(())
    }
}

fn admission() -> Admission<'static> {
    Admission {
        kind: FileKind::Other,
        way: Way::Imported,
        mime: "application/octet-stream",
        name: "private.bin",
        actor: "person",
        host: "source",
        now: 100,
        holder: None,
        signed_in_page: false,
    }
}

// spec[verify files.sync.encrypted-blocks+2]
// spec[verify files.cache.eviction-not-deletion]
#[test]
fn twelve_blocks_resume_after_seven_then_recover_without_the_origin() {
    let member = Member::default();
    let mut relay = Relay {
        stop_after: Some(7),
        ..Relay::default()
    };
    let mut data = vec![0; 12 * SYNC_BLOCK];
    for (i, block) in data.chunks_mut(SYNC_BLOCK).enumerate() {
        block[0] = i as u8;
    }
    let (anchor, meta) = {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transfer.db");
        let mut source = open_raw_for_tests(":memory:").unwrap();
        let library = Library::open(dir.path(), &mut source, [88; 32]).unwrap();
        let (meta, _) = library
            .ingest(&mut source, &data[..], admission(), data.len() as u64)
            .unwrap();
        let anchor = {
            let db = open_raw_for_tests(&path).unwrap();
            let cache = Cache::open(dir.path(), &db).unwrap();
            let anchor = cache.stage(&member, &library, &source, &meta.id).unwrap();
            assert!(cache.pending(&member).unwrap() == [anchor]);
            assert_eq!(
                cache.publish(&member, &anchor, &mut relay),
                Err(Error::Transport)
            );
            assert_eq!(relay.writes, 7);
            assert!(relay.published.is_none());
            anchor
        };
        let db = open_raw_for_tests(&path).unwrap();
        let cache = Cache::open(dir.path(), &db).unwrap();
        relay.stop_after = None;
        member.allowed.set(false);
        assert_eq!(
            cache.publish(&member, &anchor, &mut relay),
            Err(Error::Denied)
        );
        member.allowed.set(true);
        cache.publish(&member, &anchor, &mut relay).unwrap();
        assert!(cache.pending(&member).unwrap().is_empty());
        assert!(relay.published == Some(anchor));
        assert_eq!(relay.writes, 14); // Twelve blocks, one page, one root.
        assert_eq!(relay.max_probe, 12);
        assert_eq!(relay.reservations, [12, 5, 1, 1]);
        (anchor, meta)
    };

    let peer = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(peer.path(), &db).unwrap();
    relay.stop_after = Some(9); // Root, page, and seven content blocks.
    assert_eq!(
        cache.receive(&member, &anchor, &mut relay),
        Err(Error::Transport)
    );
    let mut out = Vec::new();
    assert!(cache.read(&member, &anchor, &mut out).is_err());
    assert!(out.is_empty());
    relay.stop_after = None;
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, 14);
    let saved = cache.metadata(&member, &anchor).unwrap();
    assert_eq!(saved.id, meta.id);
    assert_eq!(saved.blocks, meta.blocks);
    assert_eq!(saved.sha256, meta.sha256);
    member.active.set(false);
    assert_eq!(cache.read(&member, &anchor, &mut out), Err(Error::Denied));
    assert!(out.is_empty());
    member.active.set(true);
    cache.read(&member, &anchor, &mut out).unwrap();
    assert_eq!(out, data);
    cache.pin(&member, &anchor, true).unwrap();
    assert_eq!(
        cache.evict(&member, &anchor, &mut Probe::new(&relay)),
        Err(Error::Denied)
    );
    cache.pin(&member, &anchor, false).unwrap();
    cache
        .evict(&member, &anchor, &mut Probe::new(&relay))
        .unwrap();
    assert!(cache.read(&member, &anchor, &mut Vec::new()).is_err());
    assert_eq!(cache.metadata(&member, &anchor).unwrap().id, meta.id);
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, 26);
}

struct Pair {
    key: [u8; 32],
    paired: Cell<bool>,
    approved: Cell<bool>,
}
impl PairAuthority for Pair {
    fn paired_key(&self, _: &Pairing) -> Option<&Digest> {
        self.paired.get().then_some(&self.key)
    }
}
impl PreviewAuthority for Pair {
    fn permitted(&self, _: &Pairing, _: &std::path::Path) -> bool {
        self.approved.get()
    }
}

// spec[verify files.preview.host-reference]
// spec[verify files.preview.secret-held]
// spec[verify files.preview.range-encrypted]
#[test]
fn previews_check_scope_revision_screening_and_both_expiry_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("allowed.txt");
    let auth = Pair {
        key: [1; 32],
        paired: Cell::new(true),
        approved: Cell::new(false),
    };
    let pair = Pairing {
        host: [2; 32],
        peer: [3; 32],
        session: [4; 32],
    };
    let mut host = Previews::default();
    let mint = |host: &mut Previews, now| host.mint(&auth, pair, &path, PreviewKind::Text, now);
    std::fs::write(&path, b"API_KEY=held_fixture_text").unwrap();
    assert!(matches!(mint(&mut host, 1), Err(Error::Denied)));
    auth.approved.set(true);
    assert!(matches!(mint(&mut host, 1), Err(Error::SecretHeld(_))));
    assert!(matches!(
        host.mint(&auth, pair, &path, PreviewKind::Png, 1),
        Err(Error::Invalid)
    ));
    let text = b"line of text\n".repeat(PREVIEW_BLOCK / 13 + 1);
    std::fs::write(&path, &text).unwrap();
    assert!(matches!(
        host.mint_verified(&auth, pair, &path, PreviewKind::Text, [0; 32], 9),
        Err(Error::Changed)
    ));
    let verified = host
        .mint_verified(
            &auth,
            pair,
            &path,
            PreviewKind::Text,
            crypto::sha256(&text),
            9,
        )
        .unwrap();
    host.validate(&auth, &verified, 9).unwrap();
    let ticket = mint(&mut host, 10).unwrap();
    assert!(ticket.reference().starts_with("p_"));
    let first = host.range(&auth, &ticket, 0, 11).unwrap();
    let last = host.range(&auth, &ticket, 1, 12).unwrap();
    assert_eq!(first.object.bytes.len(), PREVIEW_BLOCK + 28);
    assert_eq!(
        &ticket.open(&auth, 0, 12, &first).unwrap()[..],
        &text[..PREVIEW_BLOCK]
    );
    assert_eq!(
        &ticket.open(&auth, 1, 12, &last).unwrap()[..],
        &text[PREVIEW_BLOCK..]
    );
    assert!(ticket.open(&auth, 1, 12, &first).is_err());
    let other = mint(&mut host, 12).unwrap();
    assert!(other.open(&auth, 0, 12, &first).is_err());
    auth.paired.set(false);
    assert!(matches!(
        ticket.open(&auth, 0, 12, &first),
        Err(Error::Denied)
    ));
    assert!(matches!(
        host.range(&auth, &ticket, 0, 13),
        Err(Error::Denied)
    ));
    auth.paired.set(true);
    assert!(host.range(&auth, &ticket, 0, 14).is_err());
    auth.approved.set(false);
    assert!(matches!(
        host.range(&auth, &other, 0, 14),
        Err(Error::Denied)
    ));
    auth.approved.set(true);
    let drift = mint(&mut host, 15).unwrap();
    std::fs::write(&path, b"replacement").unwrap();
    assert!(matches!(
        host.range(&auth, &drift, 0, 16),
        Err(Error::Changed)
    ));
    let idle = mint(&mut host, 17).unwrap();
    assert!(matches!(
        host.range(&auth, &idle, 0, 917),
        Err(Error::Expired)
    ));
    let active = mint(&mut host, 1000).unwrap();
    for now in (1000..8200).step_by(800) {
        host.range(&auth, &active, 0, now).unwrap();
    }
    let end = host.range(&auth, &active, 0, 8199).unwrap();
    assert!(matches!(
        host.range(&auth, &active, 0, 8200),
        Err(Error::Expired)
    ));
    assert!(matches!(
        active.open(&auth, 0, 8200, &end),
        Err(Error::Expired)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

fn synthetic_manifest(data: &[u8], size: u64) -> (Member, Anchor, manifest::Manifest, Relay) {
    let member = Member::default();
    let scope = crypto::Scope {
        epoch: member.epoch,
        transfer: [11; 32],
    };
    let hash = crypto::sha256(data);
    let meta = crate::manifest::FileMeta {
        id: FileId::from_digest(&[99; 32], &hash),
        kind: FileKind::Other,
        placement: crate::Placement::OnOpen,
        mime: "application/octet-stream".into(),
        way: Way::Imported,
        name: "private.bin".into(),
        made_by: "person".into(),
        origin: "source".into(),
        made_at: 1,
        sha256: crate::objects::hex(&hash),
        bytes: data.len() as u64,
        block_size: size,
        blocks: vec![format!("b_{}", "0".repeat(32)); data.len().div_ceil(size as usize).max(1)],
        held: Vec::new(),
        pins: Vec::new(),
        trash: None,
    };
    let mut relay = Relay::default();
    let manifest = manifest::Manifest::seal(scope, &member.key, meta, data, |hash, object| {
        relay.put(hash, object)
    })
    .unwrap();
    for page in &manifest.pages {
        relay.put(page.digest(), page).unwrap();
    }
    let anchor = Anchor {
        epoch: scope.epoch,
        transfer: scope.transfer,
        root: manifest.root.digest(),
    };
    relay.put(anchor.root, &manifest.root).unwrap();
    (member, anchor, manifest, relay)
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn failed_staging_discards_only_the_new_blocks_and_preserves_the_earlier_upload() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    let mut source = open_raw_for_tests(":memory:").unwrap();
    let library = Library::open(dir.path(), &mut source, [88; 32]).unwrap();
    let mut bytes = vec![0; SYNC_BLOCK + 8];
    for chunk in bytes.chunks_mut(4096) {
        chunk[0] = b'\n';
    }
    let (meta, hold) = library
        .ingest(&mut source, &bytes[..], admission(), bytes.len() as u64)
        .unwrap();
    assert!(hold.is_none());
    let member = Member::default();
    let stage = || cache.stage_for(&member, &library, &source, &meta.id, b"field");
    let prior = stage().unwrap();
    let inventory = || {
        let mut files = Vec::new();
        for transfer in std::fs::read_dir(dir.path().join("sealed-files")).unwrap() {
            for entry in std::fs::read_dir(transfer.unwrap().path()).unwrap() {
                let entry = entry.unwrap();
                if entry.file_name() != ".write-lock" {
                    files.push(entry.path());
                }
            }
        }
        files.sort();
        files
    };
    let before = inventory();
    assert_eq!(before.len(), 2);
    db.execute_batch(
        "CREATE TRIGGER fail_target BEFORE INSERT ON sealed_file_target
         BEGIN SELECT RAISE(ABORT, 'injected late failure'); END;",
    )
    .unwrap();
    assert!(matches!(stage(), Err(Error::Storage)));
    assert!(cache.pending(&member).unwrap() == [prior]);
    assert_eq!(inventory(), before);
    cache
        .publish(&member, &prior, &mut Relay::default())
        .unwrap();
    db.execute_batch("DROP TRIGGER fail_target").unwrap();
    assert!(stage().is_ok());
    assert_eq!(inventory().len(), 4);
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn reopening_skips_live_staging_and_keeps_unknown_and_replaced_bytes() {
    use crate::objects::hex;
    use vapor_os::object_dir::read_only;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cache.db");
    let transfer = [5; 32];
    let block = |byte| Object {
        bytes: vec![byte; 100],
        refs: Vec::new(),
    };
    let name = |byte| hex(&block(byte).digest());
    let db = open_raw_for_tests(&path).unwrap();
    let cache = Cache::open(root.path(), &db).unwrap();
    let dir = cache.directory(&transfer).unwrap();
    let lock = dir.lock().unwrap();
    for byte in 1..=12 {
        let mut file = dir.create(name(byte).as_ref()).unwrap();
        // The third entry was replaced after the interruption.
        std::io::Write::write_all(&mut file, &block(if byte == 3 { 4 } else { byte }).bytes)
            .unwrap();
        read_only(&file).unwrap();
        if byte != 2 {
            db.execute(
                "INSERT INTO sealed_file_staging(transfer,address) VALUES (?1,?2)",
                vapor_os::rusqlite::params![transfer, block(byte).digest()],
            )
            .unwrap();
        }
    }
    let reopen = || {
        let other = open_raw_for_tests(&path).unwrap();
        Cache::open(root.path(), &other).unwrap();
    };
    reopen();
    assert!(dir.read(name(1).as_ref()).is_ok());
    drop(lock);
    reopen();
    let pending = || {
        db.query_row("SELECT count(*) FROM sealed_file_staging", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(pending(), 3, "an open should inspect at most eight blocks");
    reopen();
    assert_eq!(pending(), 0);
    reopen();
    assert_eq!(
        dir.read(name(1).as_ref()).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(dir.read(name(2).as_ref()).is_ok());
    assert!(dir.read(name(3).as_ref()).is_ok());
    for byte in 4..=12 {
        assert!(dir.read(name(byte).as_ref()).is_err());
    }
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn staging_recovery_reaches_later_blocks_past_missing_directories() {
    use crate::objects::hex;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cache.db");
    let db = open_raw_for_tests(&path).unwrap();
    let cache = Cache::open(root.path(), &db).unwrap();
    let object = Object {
        bytes: vec![7; 100],
        refs: Vec::new(),
    };
    let name = hex(&object.digest());
    let dir = cache.directory(&[9; 32]).unwrap();
    drop(dir.lock().unwrap());
    let mut file = dir.create(name.as_ref()).unwrap();
    std::io::Write::write_all(&mut file, &object.bytes).unwrap();
    vapor_os::object_dir::read_only(&file).unwrap();
    drop(file);
    for byte in 1u8..=9 {
        db.execute(
            "INSERT INTO sealed_file_staging(transfer,address) VALUES (?1,?2)",
            vapor_os::rusqlite::params![[byte; 32], object.digest()],
        )
        .unwrap();
    }
    let reopen = || {
        let other = open_raw_for_tests(&path).unwrap();
        Cache::open(root.path(), &other).unwrap();
    };
    reopen();
    assert!(dir.read(name.as_ref()).is_ok());
    reopen();
    assert_eq!(
        dir.read(name.as_ref()).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM sealed_file_staging", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        8
    );
}

#[test]
fn discovery_keeps_an_older_unlinked_upload_in_the_same_group() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    let mut source = open_raw_for_tests(":memory:").unwrap();
    let library = Library::open(dir.path(), &mut source, [88; 32]).unwrap();
    let (meta, _) = library
        .ingest(&mut source, b"data".as_slice(), admission(), 4)
        .unwrap();
    let mut member = Member::default();
    let old = cache
        .stage_for(&member, &library, &source, &meta.id, b"target")
        .unwrap();
    cache.publish(&member, &old, &mut Relay::default()).unwrap();
    assert!(matches!(
        cache.restage(&member, &library, &source, &old, |_| Ok(())),
        Err(Error::Denied)
    ));
    member.epoch.epoch = [9; 32];
    member.key = [5; 32];
    assert!(cache.pending(&member).unwrap() == [old]);
    assert_eq!(cache.target(&member, &old), Err(Error::Denied));
    assert!(matches!(
        cache.restage(&member, &library, &source, &old, |_| Ok(())),
        Err(Error::Denied)
    ));
    member.previous = Some(old);
    let fresh = cache
        .restage(&member, &library, &source, &old, |target| {
            assert_eq!(target, b"target");
            Ok(())
        })
        .unwrap();
    assert!(cache.pending(&member).unwrap() == [fresh]);
    let mut relay = Relay::default();
    assert_eq!(
        cache.publish(&Member::default(), &old, &mut relay),
        Err(Error::Denied)
    );
    assert_eq!(relay.writes, 0);
    member.epoch.group = [3; 32];
    assert!(cache.pending(&member).unwrap().is_empty());
}

#[test]
fn staged_discovery_pages_past_an_inaccessible_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    let member = Member::default();
    for n in 0..=65u8 {
        let epoch = if n < 64 { [9; 32] } else { member.epoch.epoch };
        db.execute(
            "INSERT INTO sealed_file_transfer(root,group_id,epoch,transfer,state)
             VALUES(?1,?2,?3,?1,'staged')",
            [[n; 32], member.epoch.group, epoch],
        )
        .unwrap();
    }
    let first = cache.pending(&member).unwrap();
    assert_eq!(first.len(), 64);
    assert_eq!(first[0].root, [0; 32]);
    let next = cache.pending_after(&member, Some(first[63].root)).unwrap();
    assert_eq!(next.len(), 2);
    assert!(next.iter().all(|a| a.epoch == member.epoch));
    assert_eq!(next[0].root, [64; 32]);
}

#[test]
fn a_restored_manifest_needs_a_verified_replacement_before_repair() {
    let (member, anchor, manifest, mut relay) = synthetic_manifest(b"two parts", 8);
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    cache.pin(&member, &anchor, true).unwrap();
    let page = manifest.pages[0].digest();
    let before = relay.reads;
    db.execute(
        "DELETE FROM sealed_file_manifest WHERE root=?1 AND address=?2",
        [anchor.root, page],
    )
    .unwrap();
    let mut out = Vec::new();
    let valid = relay.objects[&page].clone();
    relay.objects.get_mut(&page).unwrap().refs.clear();
    assert_eq!(
        cache.receive_and_read(&member, &anchor, &mut relay, &mut out),
        Err(Error::Invalid)
    );
    assert!(out.is_empty());
    assert!(cache.state(&member, &anchor).is_err());
    relay.objects.insert(page, valid);
    cache
        .receive_and_read(&member, &anchor, &mut relay, &mut out)
        .unwrap();
    assert_eq!(out, b"two parts");
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: true })
    );
    db.execute(
        "UPDATE sealed_file_manifest SET ciphertext=zeroblob(length(ciphertext)) WHERE address=?1",
        [anchor.root],
    )
    .unwrap();
    assert_eq!(cache.state(&member, &anchor), Err(Error::Invalid));
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, before + 3);
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: true })
    );
    db.execute(
        "UPDATE sealed_file_manifest SET refs=x'' WHERE address=?1",
        [page],
    )
    .unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, before + 5);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sealed_file_damaged_manifest",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: true })
    );
}

// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn a_missing_root_and_a_page_with_damaged_refs_recover_together() {
    let (member, anchor, manifest, mut relay) = synthetic_manifest(b"two parts", 8);
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    cache.pin(&member, &anchor, true).unwrap();
    let page = manifest.pages[0].digest();
    db.execute(
        "DELETE FROM sealed_file_manifest WHERE address=?1",
        [anchor.root],
    )
    .unwrap();
    db.execute(
        "UPDATE sealed_file_manifest SET refs=x'' WHERE address=?1",
        [page],
    )
    .unwrap();
    let before = relay.reads;
    cache.receive(&member, &anchor, &mut relay).unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert!(relay.reads <= before + 3);
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: true })
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sealed_file_damaged_manifest WHERE address=?1 AND refs=x''",
            [page],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn a_ready_transfer_must_check_local_bytes_before_a_pin_and_repair_only_damaged_blocks() {
    let data = b"first---second--";
    let (member, anchor, manifest, mut relay) = synthetic_manifest(data, 8);
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    let folder = dir
        .path()
        .join("sealed-files")
        .join(crate::objects::hex(&anchor.transfer));
    let path = folder.join(crate::objects::hex(&manifest.hashes[0]));
    let before = relay.reads;
    std::fs::rename(&path, dir.path().join("withheld")).unwrap();
    assert_eq!(cache.pin(&member, &anchor, true), Err(Error::Incomplete));
    assert_eq!(cache.state(&member, &anchor), Err(Error::Incomplete));
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, before + 1);
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: false })
    );
    cache.pin(&member, &anchor, true).unwrap();

    // Refuse an invalid replacement without displacing the original bytes.
    std::fs::rename(&path, dir.path().join("other")).unwrap();
    let mut corrupt = relay.objects[&manifest.hashes[0]].clone();
    corrupt.bytes[0] ^= 1;
    std::fs::write(&path, &corrupt.bytes).unwrap();
    vapor_os::object_dir::read_only(&std::fs::File::open(&path).unwrap()).unwrap();
    let saved = relay
        .objects
        .insert(manifest.hashes[0], corrupt.clone())
        .unwrap();
    assert_eq!(
        cache.receive(&member, &anchor, &mut relay),
        Err(Error::Invalid)
    );
    assert_eq!(std::fs::read(&path).unwrap(), corrupt.bytes);
    assert_eq!(cache.state(&member, &anchor), Err(Error::Invalid));
    relay.objects.insert(manifest.hashes[0], saved);
    cache.receive(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.reads, before + 3);
    assert_eq!(
        cache.state(&member, &anchor),
        Ok(CacheState::Ready { pinned: true })
    );
    let mut out = Vec::new();
    cache.read(&member, &anchor, &mut out).unwrap();
    assert_eq!(out, data);
    assert!(
        std::fs::read_dir(folder)
            .unwrap()
            .flatten()
            .any(|entry| std::fs::read(entry.path()).is_ok_and(|bytes| bytes == corrupt.bytes))
    );
}

#[test]
fn prior_epochs_allow_only_explicit_live_read_grants() {
    let (_, anchor, _, mut relay) = synthetic_manifest(b"old file", 4);
    let peer = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(peer.path(), &db).unwrap();
    let mut member = Member {
        key: [8; 32],
        epoch: Epoch {
            group: [1; 32],
            epoch: [4; 32],
        },
        ..Member::default()
    };
    assert_eq!(
        cache.receive(&member, &anchor, &mut relay),
        Err(Error::Denied)
    );
    member.previous = Some(anchor);
    cache.receive(&member, &anchor, &mut relay).unwrap();
    let mut clear = Vec::new();
    cache.read(&member, &anchor, &mut clear).unwrap();
    assert_eq!(clear, b"old file");
    assert_eq!(
        cache.publish(&member, &anchor, &mut relay),
        Err(Error::Denied)
    );
    member.active.set(false);
    assert_eq!(
        cache.read(&member, &anchor, &mut Vec::new()),
        Err(Error::Denied)
    );
    member.active.set(true);
    member.epoch.group = [99; 32];
    assert_eq!(
        cache.read(&member, &anchor, &mut Vec::new()),
        Err(Error::Denied)
    );
}

#[test]
fn a_published_file_with_no_local_field_commit_remains_pending_after_restart() {
    let member = Member::default();
    let mut relay = Relay::default();
    let dir = tempfile::tempdir().unwrap();
    let mut source = open_raw_for_tests(":memory:").unwrap();
    let library = Library::open(dir.path(), &mut source, [7; 32]).unwrap();
    let (meta, _) = library
        .ingest(&mut source, b"fixture".as_slice(), admission(), 7)
        .unwrap();
    let path = dir.path().join("resume.db");
    let target = b"private synthetic destination";
    let anchor = {
        let db = open_raw_for_tests(&path).unwrap();
        let cache = Cache::open(dir.path(), &db).unwrap();
        let anchor = cache
            .stage_for(&member, &library, &source, &meta.id, target)
            .unwrap();
        cache.publish(&member, &anchor, &mut relay).unwrap();
        assert!(cache.pending(&member).unwrap() == [anchor]);
        anchor
    };
    assert!(
        !std::fs::read(&path)
            .unwrap()
            .windows(target.len())
            .any(|w| w == target)
    );
    let db = open_raw_for_tests(&path).unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    member.allowed.set(false);
    assert!(cache.target(&member, &anchor).is_err());
    member.allowed.set(true);
    assert_eq!(cache.target(&member, &anchor).unwrap().as_slice(), target);
    cache.publish(&member, &anchor, &mut relay).unwrap();
    assert_eq!(relay.writes, 3);
    cache.linked(&member, &anchor).unwrap();
    assert!(cache.pending(&member).unwrap().is_empty());
    let mut local = admission();
    local.kind = FileKind::Export;
    let (restricted, _) = library
        .ingest(&mut source, b"export".as_slice(), local, 6)
        .unwrap();
    assert!(matches!(
        cache.stage(&member, &library, &source, &restricted.id),
        Err(Error::Denied)
    ));
}

// spec[verify files.cache.eviction-not-deletion]
#[test]
fn phone_eviction_requires_all_exact_readbacks_and_a_fresh_full_replica_signature() {
    let (mut member, anchor, manifest, mut relay) = synthetic_manifest(b"two blocks", 8);
    let peer = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(peer.path(), &db).unwrap();
    member.phone = true;
    cache.receive(&member, &anchor, &mut relay).unwrap();
    let mut probe = Probe::new(&relay);
    assert_eq!(
        cache.evict(&member, &anchor, &mut probe),
        Err(Error::Denied)
    );
    let signer = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    probe.signer = Some(&signer);
    assert_eq!(
        cache.evict(&member, &anchor, &mut probe),
        Err(Error::Denied)
    );
    member.replica = Some(signer.public_key().as_ref().try_into().unwrap());
    assert_eq!(
        cache.evict(&member, &anchor, &mut probe),
        Err(Error::Invalid)
    );
    probe.stale = None;
    probe.wrong_generation = manifest.hashes.last().copied();
    assert_eq!(
        cache.evict(&member, &anchor, &mut probe),
        Err(Error::Changed)
    );
    let last = *manifest.hashes.last().unwrap();
    relay.objects.get_mut(&last).unwrap().bytes[0] ^= 1;
    assert_eq!(
        cache.evict(&member, &anchor, &mut Probe::new(&relay)),
        Err(Error::Invalid)
    );
    cache.read(&member, &anchor, std::io::sink()).unwrap();
    relay.objects.get_mut(&last).unwrap().bytes[0] ^= 1;
    let mut probe = Probe::new(&relay);
    probe.signer = Some(&signer);
    cache.evict(&member, &anchor, &mut probe).unwrap();
    assert_eq!(cache.state(&member, &anchor).unwrap(), CacheState::Evicted);
}

// spec[verify files.cache.eviction-not-deletion]
#[test]
fn eviction_preserves_substituted_bytes_even_after_verified_readback() {
    use crate::objects::hex;
    let (member, anchor, manifest, mut relay) = synthetic_manifest(b"two parts", 8);
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    cache.receive(&member, &anchor, &mut relay).unwrap();
    let path = dir
        .path()
        .join("sealed-files")
        .join(hex(&anchor.transfer))
        .join(hex(&manifest.hashes[0]));
    let replacement = dir.path().join("replacement");
    let mut independent = relay.objects[&manifest.hashes[0]].bytes.clone();
    independent[0] ^= 1;
    std::fs::write(&replacement, &independent).unwrap();
    vapor_os::object_dir::read_only(&std::fs::File::open(&replacement).unwrap()).unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert_eq!(cache.state(&member, &anchor), Err(Error::Invalid));
    let result = cache.evict(&member, &anchor, &mut Probe::new(&relay));
    assert_eq!(std::fs::read(&path).ok(), Some(independent));
    assert_eq!(result, Err(Error::Invalid));
}

// spec[verify crypto.sync.opaque-keys-and-blobs]
#[test]
fn paged_metadata_preserves_order_and_authenticates_the_outer_graph() {
    let data = vec![7; 1024];
    let (member, anchor, manifest, mut relay) = synthetic_manifest(&data, 1);
    assert_eq!(manifest.pages.len(), 16);
    assert!(
        manifest
            .pages
            .iter()
            .all(|p| p.refs.len() == 64 && p.bytes.len() <= MAX_MANIFEST_BYTES)
    );
    assert_eq!(manifest.root.refs.len(), 16);
    assert!(manifest.root.bytes.len() <= MAX_MANIFEST_BYTES);
    let open = |anchor: &Anchor, root: Object, relay: &mut Relay| {
        manifest::Manifest::open(anchor, &member.key, root, |hash| {
            relay.get(hash, MAX_MANIFEST_BYTES)
        })
    };
    let checked = open(&anchor, manifest.root.clone(), &mut relay).unwrap();
    assert_eq!(checked.hashes, manifest.hashes);
    assert_eq!(checked.meta.blocks, manifest.meta.blocks);
    let mut tampered = manifest.root.clone();
    tampered.refs.remove(0);
    assert!(open(&anchor, tampered, &mut relay).is_err());
    let mut replay = anchor;
    replay.transfer[0] ^= 1;
    assert!(open(&replay, manifest.root.clone(), &mut relay).is_err());
    let mut replay = anchor;
    replay.epoch.group[0] ^= 1;
    assert!(open(&replay, manifest.root.clone(), &mut relay).is_err());
    let mut replay = anchor;
    replay.epoch.epoch[0] ^= 1;
    assert!(open(&replay, manifest.root.clone(), &mut relay).is_err());
    let page_hash = manifest.pages[0].digest();
    let mut page = manifest.pages[0].clone();
    page.refs.swap(0, 1);
    relay.objects.insert(page_hash, page);
    assert!(open(&anchor, manifest.root.clone(), &mut relay).is_err());
    relay.objects.insert(page_hash, manifest.pages[1].clone());
    assert!(open(&anchor, manifest.root, &mut relay).is_err());
}

#[test]
fn bad_key_ciphertext_order_and_file_digest_never_admit_plaintext() {
    let (member, anchor, manifest, mut relay) = synthetic_manifest(b"first---second--", 8);
    let dir = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &db).unwrap();
    let mut wrong = Member::default();
    wrong.key[0] ^= 1;
    assert_eq!(
        cache.receive(&wrong, &anchor, &mut relay),
        Err(Error::Invalid)
    );
    let first = manifest.hashes[0];
    let original = relay.objects[&first].clone();
    relay
        .objects
        .insert(first, relay.objects[&manifest.hashes[1]].clone());
    assert_eq!(
        cache.receive(&member, &anchor, &mut relay),
        Err(Error::Invalid)
    );
    let mut changed = original.clone();
    changed.bytes[13] ^= 1;
    relay.objects.insert(first, changed);
    assert_eq!(
        cache.receive(&member, &anchor, &mut relay),
        Err(Error::Invalid)
    );
    let mut output = Vec::new();
    assert_eq!(
        cache.read(&member, &anchor, &mut output),
        Err(Error::Incomplete)
    );
    assert!(cache.metadata(&member, &anchor).is_err());
    assert!(output.is_empty());
    relay.objects.insert(first, original);
    cache.receive(&member, &anchor, &mut relay).unwrap();

    // A key holder can author an otherwise valid root with a wrong whole-file
    // hash. Every block authenticates, so admission depends on the final hash.
    let scope = anchor.scope();
    let mut plain = scope
        .open(&member.key, crypto::ROOT, &[], &manifest.root)
        .unwrap();
    let start = plain
        .windows(64)
        .position(|s| s == manifest.meta.sha256.as_bytes())
        .unwrap();
    plain[start] = if plain[start] == b'0' { b'1' } else { b'0' };
    let root = scope
        .seal(
            &member.key,
            crypto::ROOT,
            &[],
            manifest.root.refs.clone(),
            &plain,
        )
        .unwrap();
    let bad = Anchor {
        root: root.digest(),
        ..anchor
    };
    relay.objects.insert(bad.root, root);
    let peer = tempfile::tempdir().unwrap();
    let db = open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(peer.path(), &db).unwrap();
    assert_eq!(
        cache.receive(&member, &bad, &mut relay),
        Err(Error::Invalid)
    );
    assert_eq!(
        cache.read(&member, &bad, &mut output),
        Err(Error::Incomplete)
    );
    assert!(output.is_empty());
}

#[test]
fn block_context_separates_previews_and_binds_position_shape_and_epoch() {
    let member = Member::default();
    let scope = crypto::Scope {
        epoch: member.epoch,
        transfer: [8; 32],
    };
    let total = PREVIEW_BLOCK as u64 * 2;
    let bytes = vec![9; PREVIEW_BLOCK];
    let durable = crypto::Blocks::file(scope, "same", total, PREVIEW_BLOCK as u64).unwrap();
    let block = durable.seal(&member.key, 0, &bytes).unwrap();
    assert!(durable.open(&member.key, 1, &block).is_err());
    assert!(durable.open(&member.key, usize::MAX, &block).is_err());
    for shape in [
        crypto::Blocks::preview(scope, "same", total).unwrap(),
        crypto::Blocks::file(scope, "other", total, PREVIEW_BLOCK as u64).unwrap(),
        crypto::Blocks::file(scope, "same", total - 1, PREVIEW_BLOCK as u64).unwrap(),
        crypto::Blocks::file(scope, "same", total, SYNC_BLOCK as u64).unwrap(),
    ] {
        assert!(shape.open(&member.key, 0, &block).is_err());
    }
    assert!(crypto::Blocks::file(scope, "id", u64::MAX, 0).is_err());
    assert!(crypto::Blocks::file(scope, "id", 7, 0).is_err());
    assert!(crypto::Blocks::file(scope, "id", 4097, 1).is_err());
    let empty = crypto::Blocks::file(scope, "empty", 0, SYNC_BLOCK as u64).unwrap();
    let block = empty.seal(&member.key, 0, &[]).unwrap();
    assert!(empty.open(&member.key, 0, &block).unwrap().is_empty());
}
