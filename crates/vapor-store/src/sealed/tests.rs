// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use fixture::{clock, pair};
use vapor_device::{Cap, Chain, Freeze, HostId, JoinVia, ServedAt};

pub(super) struct Fixture {
    chain: Chain,
    first: DeviceKeys,
    second: DeviceKeys,
}
impl Fixture {
    pub(super) fn new() -> Self {
        let (chain, first, second) = pair();
        Self {
            chain,
            first,
            second,
        }
    }
    pub(super) fn writer(&self) -> Writer<'_> {
        Writer::new(&self.chain, &self.first).unwrap()
    }
    pub(super) fn reader(&self) -> Reader<'_> {
        Reader::new(&self.chain, &self.first).unwrap()
    }
    pub(super) fn peer(&self) -> Writer<'_> {
        Writer::new(&self.chain, &self.second).unwrap()
    }
    pub(super) fn field(&self, ms: u64) -> Field {
        Field {
            namespace: "personal".into(),
            table_name: "mission".into(),
            pk: "2".repeat(64),
            col_name: "note".into(),
            col_hlc: format!("{ms:013}0000-{}", self.writer().stamp_suffix()),
            blob_refs: vec![],
        }
    }
    pub(super) fn peer_field(&self, ms: u64) -> Field {
        Field {
            col_hlc: format!("{ms:013}0000-{}", self.peer().stamp_suffix()),
            ..self.field(ms)
        }
    }
    pub(super) fn remove_peer(&mut self, ictr: u64, digest: &str) {
        let bytes =
            std::array::from_fn(|i| u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap());
        let cut = Freeze {
            device: self.second.device(),
            ictr,
            ihash: Hash(bytes),
        };
        self.chain = self
            .writer()
            .remove(self.second.device(), vec![cut], clock(3), ServedAt(3))
            .unwrap();
    }
}

#[test]
// spec[verify crypto.device.hybrid-box]
// spec[verify crypto.sync.column-sealed]
fn a_removed_member_cannot_open_the_new_epoch() {
    let mut f = Fixture::new();
    let before = f.chain.clone();
    let old = f
        .writer()
        .seal(f.field(9), b"on the flight", 1, &"0".repeat(64))
        .unwrap();
    assert_eq!(&*f.peer().reader().open(&old).unwrap(), b"on the flight");
    f.remove_peer(0, &"0".repeat(64));
    assert!(Reader::new(&f.chain, &f.second).is_err());
    let new = f
        .writer()
        .seal(f.field(10), b"after the flight", 2, &old.hash())
        .unwrap();
    assert_ne!(old.key_epoch, new.key_epoch);
    assert!(Reader::new(&before, &f.second).unwrap().open(&new).is_err());
    assert_eq!(&*f.reader().open(&old).unwrap(), b"on the flight");
}

#[test]
// spec[verify crypto.sync.opaque-keys-and-blobs]
fn field_membership_and_detached_references_are_authenticated() {
    let f = Fixture::new();
    let mut a = f.field(12);
    a.col_name = "attachment".into();
    a.blob_refs = vec!["a".repeat(64)];
    let first = f
        .writer()
        .seal(a.clone(), b"root", 1, &"0".repeat(64))
        .unwrap();
    let second = f
        .peer()
        .seal(f.peer_field(13), b"caption", 1, &"0".repeat(64))
        .unwrap();
    assert_eq!(&*f.reader().open(&second).unwrap(), b"caption");
    assert_eq!(&*f.reader().open(&first).unwrap(), b"root");
    let mut switched = first.clone();
    switched.field.blob_refs[0] = "c".repeat(64);
    assert!(f.reader().open(&switched).is_err());
    // Even re-signing a tampered routing field cannot repair its AEAD tag.
    switched.sig = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        f.first.sign(&switched.signing_bytes()).0,
    );
    assert!(f.reader().authenticate(&switched).is_ok());
    assert!(f.reader().open(&switched).is_err());
    a.pk = "private/project".into();
    assert!(f.writer().seal(a, b"root", 1, &"0".repeat(64)).is_err());
}

#[test]
fn values_with_a_retirement_setting_stay_out_of_the_immutable_journal() {
    let f = Fixture::new();
    for (table, name) in [
        ("session", "digest"),
        ("session", "prompt"),
        ("settings", "derived_text"),
    ] {
        let mut field = f.field(13);
        field.table_name = table.into();
        field.col_name = name.into();
        assert!(
            f.writer()
                .seal(field, b"private", 1, &"0".repeat(64))
                .is_err()
        );
    }
}

#[test]
// spec[verify sync.sealed.companion-cutover]
fn every_member_including_an_idle_phone_must_sign_at_the_same_head() {
    let f = Fixture::new();
    let first = f.writer().advertise();
    let second = f.peer().advertise();
    assert!(
        !f.reader()
            .all_support_sealing(&[first.clone(), first.clone()])
    );
    assert!(
        f.writer()
            .end_legacy(std::slice::from_ref(&first), clock(3), ServedAt(3))
            .is_err()
    );
    let both = [first, second];
    let next = f.writer().end_legacy(&both, clock(3), ServedAt(3)).unwrap();
    assert!(
        !Reader::new(&next, &f.first)
            .unwrap()
            .all_support_sealing(&both)
    );
}

#[test]
fn historical_keys_require_an_authenticated_grant_for_this_recipient() {
    let f = Fixture::new();
    let old = f
        .writer()
        .seal(f.field(8), b"a prior edit", 1, &"0".repeat(64))
        .unwrap();
    let epoch = f.chain.head().epoch_id();
    let rotated = f.writer().rotate(clock(3), ServedAt(3)).unwrap();
    let phone = DeviceKeys::from_seeds(&[7; 32], &[8; 32]).unwrap();
    let participant = phone.participant(
        HostId::parse("host_33333333333333333333333333333333").unwrap(),
        vec![Cap::PartialReplica],
    );
    let chain = Writer::new(&rotated, &f.first)
        .unwrap()
        .enroll(
            participant,
            JoinVia::Code,
            Hash::of(b"phone"),
            clock(4),
            ServedAt(4),
        )
        .unwrap();
    let grant = Writer::new(&chain, &f.first)
        .unwrap()
        .grant_history(&phone.device(), epoch)
        .unwrap();
    let mut reader = Reader::new(&chain, &phone).unwrap();
    assert!(reader.open(&old).is_err());
    let mut altered = grant.clone();
    altered.wrapped.replace_range(..1, "!");
    assert!(reader.install_history(&altered).is_err());
    assert!(
        Reader::new(&chain, &f.second)
            .unwrap()
            .install_history(&grant)
            .is_err()
    );
    reader.install_history(&grant).unwrap();
    assert_eq!(&*reader.open(&old).unwrap(), b"a prior edit");

    let mut writer = Writer::new(&chain, &phone).unwrap();
    let db = crate::VaporStore::open_in_memory("phone").unwrap();
    db.bind_sync_account("https://relay.invalid/", "test")
        .unwrap();
    db.pin_sealed_head(writer.reader(), None).unwrap();
    let page = [(1, old)];
    assert!(db.receive_sealed(writer.reader(), &page, 10, 10).is_err());
    assert_eq!(db.sealed_progress(writer.reader()).unwrap().cursor, 0);
    assert!(writer.install_history(&altered).is_err());
    writer.install_history(&grant).unwrap();
    assert_eq!(
        db.receive_sealed(writer.reader(), &page, 10, 10)
            .unwrap()
            .cursor,
        1
    );
    let field = Field {
        col_hlc: db.sealed_next_stamp(&writer, 11).unwrap(),
        ..f.field(11)
    };
    let reply = db.queue_sealed_field(&writer, field, b"received").unwrap();
    assert_eq!(&*writer.reader().open(&reply).unwrap(), b"received");
}
