// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::sealed_files::http::FileAccount;
use vapor_device::{Cap, Chain, HostId, JoinVia};
use vapor_store::sealed::{DeviceKeys, Pairing};

fn install<'a>(
    db: &'a VaporStore,
    keys: &DeviceKeys,
    group: &Chain,
    cutoff: &[Advertisement],
    added: &[Advertisement],
    previous: Option<&str>,
) -> Result<FileAccount<'a>> {
    let origin = "https://relay.invalid";
    db.bind_sync_account(origin, "account").unwrap();
    let mut packets = fixture::packets(group, cutoff);
    // A join after cutoff carries fresh signatures from every member of
    // the resulting group, including the replacement.
    if !added.is_empty() {
        let last = packets.last_mut().unwrap();
        let mut join: serde_json::Value = serde_json::from_slice(last).unwrap();
        join["advertisements"] = serde_json::json!(added);
        *last = serde_json::to_vec(&join).unwrap();
    }
    FileAccount::install(
        db,
        Pairing {
            origin,
            account: "account",
            group_id: &hex(group.group_id().0),
            head: &hex(group.head().hash().0),
            device: &keys.device(),
        },
        previous,
        &packets.iter().map(Vec::as_slice).collect::<Vec<_>>(),
    )
}

fn with_sender(
    policy: &dyn Policy,
    run: impl FnOnce(&Source, &Writer<'_>, &crate::sealed_files::http::PairedFiles<'_>),
) {
    let (prior, a, b) = fixture::pair();
    let owner = Writer::new(&prior, &a).unwrap();
    let cutoff = [
        owner.advertise(),
        Writer::new(&prior, &b).unwrap().advertise(),
    ];
    let chain = owner
        .end_legacy(&cutoff, fixture::clock(3), ServedAt(3))
        .unwrap();
    let writer = Writer::new(&chain, &a).unwrap();
    let members = [
        writer.advertise(),
        Writer::new(&chain, &b).unwrap().advertise(),
    ];
    let source = Source::new(writer.reader());
    let target = Pairing {
        origin: "https://fixture.invalid/",
        account: "test",
        group_id: &writer.group_id(),
        head: &writer.head(),
        device: &a.device(),
    };
    let wire = fixture::packets(&chain, &cutoff);
    let packets = wire.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let account = FileAccount::install(&source.db, target, Some(target.head), &packets).unwrap();
    let cache = source.cache();
    let session = account.open(&a, &members, policy, &cache).unwrap();
    run(&source, &writer, &session);
}

// spec[verify files.sync.only-vapor-files]
#[test]
fn file_recovery_skips_unsigned_attachments_but_waits_for_the_signed_journal() {
    let gate = Access::approved();
    with_sender(&gate, |source, writer, session| {
        let origin = source.origin();
        let other = Source::new(writer.reader());
        assert_eq!(session.next_upload(other.origin()), Err(Error::Denied));
        assert_eq!(session.next_upload(origin), Ok(None));
        let client = session.client().unwrap();
        let post = client.prepare(origin, &source.id, &field(writer)).unwrap();
        assert_eq!(client.upload_status(origin, &post), Err(Error::Invalid));
        assert_eq!(session.next_upload(origin), Ok(None));
        let stage = session.stage(origin, &source.id, NOW).unwrap();
        assert_eq!(session.next_upload(origin).unwrap().unwrap().key, stage.key);
        gate.live.set(false);
        assert_eq!(session.next_upload(origin), Err(Error::Denied));
        gate.live.set(true);
        client
            .publish(origin, writer, &post, &mut Objects::default())
            .unwrap();
        assert_eq!(session.next_upload(origin), Err(Error::Changed));
        assert!(client.retry_file(origin, &stage.key).unwrap() == stage.anchor);
    });
}

// spec[verify files.sync.only-vapor-files]
#[test]
fn file_recovery_reaches_a_second_page_after_the_first_files_lose_approval() {
    struct Selected(std::cell::RefCell<Option<FileId>>);
    impl Policy for Selected {
        fn qualified(&self, _: &Reader<'_>) -> bool {
            true
        }
        fn role(&self) -> Role {
            Role::Desktop
        }
        fn may_publish(&self, id: &FileId) -> bool {
            self.0.borrow().as_ref().is_none_or(|only| only == id)
        }
    }
    let gate = Selected(Default::default());
    with_sender(&gate, |source, writer, session| {
        let origin = source.origin();
        let client = session.client().unwrap();
        let mut sql = SqliteConn::open_file(&source.dir.path().join("vapor.db"))
            .unwrap()
            .into_companion_connection();
        let mut staged = vec![];
        for n in 0..65u8 {
            let data = [b'x', n];
            let (meta, _) = source
                .library
                .ingest(
                    &mut sql,
                    data.as_slice(),
                    admission("selected.bin"),
                    data.len() as u64,
                )
                .unwrap();
            let file = session.stage(origin, &meta.id, NOW + u64::from(n)).unwrap();
            staged.push((file, meta.id, data));
        }
        staged.sort_by_key(|(file, ..)| file.anchor.root);
        let (last, id, body) = staged.pop().unwrap();
        let first_page = client.pending().unwrap();
        assert_eq!(first_page.len(), 64);
        assert!(first_page.iter().all(|a| a.root < last.anchor.root));
        *gate.0.borrow_mut() = Some(id);
        assert!(matches!(
            client.retry_file(origin, &staged[0].0.key),
            Err(Error::Denied)
        ));
        assert!(client.retry_file(origin, &last.key).unwrap() == last.anchor);
        assert_eq!(session.next_upload(origin).unwrap().unwrap().key, last.key);
        source
            .library
            .ingest(&mut sql, body.as_slice(), admission(".env.local"), 2)
            .unwrap();
        assert_eq!(session.next_upload(origin), Err(Error::Denied));

        // After signing, loss of approval must hold the whole journal.
        *gate.0.borrow_mut() = None;
        let first = &staged[0].0;
        client
            .publish(origin, writer, &first.anchor, &mut Objects::default())
            .unwrap();
        assert_eq!(session.next_upload(origin).unwrap().unwrap().key, first.key);
        *gate.0.borrow_mut() = Some(staged[1].1.clone());
        assert!(client.retry_file(origin, &staged[1].0.key).is_ok());
        assert_eq!(session.next_upload(origin), Err(Error::Denied));
    });
}

struct Quota;
impl RelayHttp for Quota {
    fn post(&mut self, _: &str, _: &[u8], _: usize) -> Result<Reply> {
        Ok(Reply {
            status: 413,
            ..Reply::default()
        })
    }
}

// spec[verify sync.sealed.companion-cutover]
#[cfg(feature = "surface")]
#[tokio::test]
async fn the_workspace_must_confirm_a_fresh_file_session_after_suspension() {
    use crate::mobile_replica::SurfaceReplica;
    let (prior, a, b) = fixture::pair();
    let owner = Writer::new(&prior, &a).unwrap();
    let ads = [
        owner.advertise(),
        Writer::new(&prior, &b).unwrap().advertise(),
    ];
    let group = owner
        .end_legacy(&ads, fixture::clock(3), ServedAt(3))
        .unwrap();
    let members = [
        Writer::new(&group, &a).unwrap().advertise(),
        Writer::new(&group, &b).unwrap().advertise(),
    ];
    let expected = Pairing {
        origin: "https://relay.invalid",
        account: "account",
        group_id: &hex(group.group_id().0),
        head: &hex(group.head().hash().0),
        device: &b.device(),
    };
    let wire = fixture::packets(&group, &ads);
    let packets = wire.iter().map(Vec::as_slice).collect::<Vec<_>>();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workspace.db");
    let workspace = SurfaceReplica::open("phone".into(), path.to_str().unwrap().into()).unwrap();
    let sign_in = || workspace.sync_read_only_fixture(expected.origin, expected.account);
    let install = |previous| workspace.install_file_account(expected, previous, &packets);
    assert!(matches!(install(None), Err(Error::Denied)));
    assert_eq!(sign_in().await.status, 200);
    let account = install(None).unwrap();
    let gate = Access::approved();
    let sql = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
    let cache = Cache::open(dir.path(), &sql).unwrap();
    let session = account.open(&b, &members, &gate, &cache).unwrap();
    let client = session.client().unwrap();
    assert!(session.delivered_after(None, 1).unwrap().is_empty());
    workspace.suspend_access().unwrap();
    assert!(matches!(install(Some(expected.head)), Err(Error::Denied)));
    assert!(client.pending().is_err());
    assert_eq!(sign_in().await.status, 200);
    assert!(client.pending().is_err());
    assert!(session.delivered_after(None, 1).is_err());
    let fresh = install(Some(expected.head)).unwrap();
    assert!(fresh.open(&b, &members, &gate, &cache).is_ok());
}

// spec[verify sync.sealed.companion-cutover]
// spec[verify files.sync.encrypted-blocks+2]
#[test]
fn lost_phone_stops_at_removal_and_replacement_needs_its_own_history_grant() {
    let (both, desktop, phone) = fixture::pair();
    let owner = Writer::new(&both, &desktop).unwrap();
    let cutoff = [
        owner.advertise(),
        Writer::new(&both, &phone).unwrap().advertise(),
    ];
    let chain = owner
        .end_legacy(&cutoff, fixture::clock(3), ServedAt(3))
        .unwrap();
    let writer = Writer::new(&chain, &desktop).unwrap();
    let lost = Writer::new(&chain, &phone).unwrap();
    let members = [writer.advertise(), lost.advertise()];
    let gate = Access::approved();
    let source = Source::new(writer.reader());
    let cache = source.cache();
    let app = Client::new(&source.db, &cache, writer.reader(), &members, &gate).unwrap();
    let staged = app
        .stage_file(source.origin(), &writer, &source.id, NOW)
        .unwrap();
    let key = &staged.key;
    let mut objects = Objects::default();
    let item = app
        .publish(source.origin(), &writer, &staged.anchor, &mut objects)
        .unwrap();
    let page = [(1, item)];
    let mut relay = Hosted {
        objects: &objects,
        calls: 0,
    };
    let old = VaporStore::open_in_memory("lost").unwrap();
    let account = install(&old, &phone, &chain, &cutoff, &[], None).unwrap();
    old.receive_sealed(lost.reader(), &page, NOW, NOW).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let sql = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
    let local = Cache::open(dir.path(), &sql).unwrap();
    assert!(account.open(&desktop, &members, &gate, &local).is_err());
    assert!(account.open(&phone, &cutoff, &gate, &local).is_err());
    let device = account.open(&phone, &members, &gate, &local).unwrap();
    let file = device.client().unwrap();
    let mut out = vec![];
    assert_eq!(
        file.open_file(key, &mut Quota, None, &mut out),
        Err(Error::Limit)
    );
    assert!(out.is_empty());
    assert!(!file.file_status(key).unwrap().offline);
    file.open_file(key, &mut relay, None, &mut out).unwrap();
    assert_eq!(out, CONTENT);
    assert!(file.file_status(key).unwrap().offline);

    let removed = writer
        .remove(
            phone.device(),
            vec![Freeze {
                device: phone.device(),
                ictr: 0,
                ihash: Hash::EMPTY,
            }],
            fixture::clock(4),
            ServedAt(4),
        )
        .unwrap();
    let next = install(&old, &phone, &removed, &cutoff, &[], Some(&writer.head())).unwrap();
    let survivor = Writer::new(&removed, &desktop).unwrap();
    assert!(
        next.open(&phone, &[survivor.advertise()], &gate, &local)
            .is_err()
    );
    assert!(device.client().is_err());
    assert!(device.delivered_after(None, 1).is_err());
    out.clear();
    assert!(file.open_file_offline(key, &mut out).is_err());
    assert!(out.is_empty());
    assert!(!old.legacy_content_allowed().unwrap());

    let new = DeviceKeys::from_seeds(&[7; 32], &[8; 32]).unwrap();
    let joined = survivor
        .enroll(
            new.participant(
                HostId::parse("host_33333333333333333333333333333333").unwrap(),
                vec![Cap::PartialReplica],
            ),
            JoinVia::Qr,
            Hash::of(b"replacement"),
            fixture::clock(5),
            ServedAt(5),
        )
        .unwrap();
    let owner = Writer::new(&joined, &desktop).unwrap();
    let mut receiver = Writer::new(&joined, &new).unwrap();
    let current = [owner.advertise(), receiver.advertise()];
    let replacement = VaporStore::open_in_memory("replacement").unwrap();
    assert!(install(&replacement, &new, &joined, &cutoff, &[], None).is_err());
    let account = install(&replacement, &new, &joined, &cutoff, &current, None).unwrap();
    let dest = tempfile::tempdir().unwrap();
    let conn = vapor_store::sqlite_ffi::open_raw_for_tests(":memory:").unwrap();
    let empty = Cache::open(dest.path(), &conn).unwrap();
    let mut reopened = account.open(&new, &current, &gate, &empty).unwrap();
    let epoch = chain.head().epoch_id();
    assert!(owner.grant_history(&phone.device(), epoch).is_err());
    let grant = owner.grant_history(&new.device(), epoch).unwrap();
    assert!(
        replacement
            .receive_sealed(receiver.reader(), &page, NOW, NOW)
            .is_err()
    );
    assert_eq!(
        replacement
            .sealed_progress(receiver.reader())
            .unwrap()
            .cursor,
        0
    );
    receiver.install_history(&grant).unwrap();
    replacement
        .receive_sealed(receiver.reader(), &page, NOW, NOW)
        .unwrap();
    let mut altered = grant.clone();
    altered.wrapped.replace_range(..1, "!");
    assert!(reopened.install_history(&altered).is_err());
    let calls = relay.calls;
    assert!(
        reopened
            .client()
            .unwrap()
            .open_file(key, &mut relay, None, &mut out)
            .is_err()
    );
    assert_eq!(relay.calls, calls);
    assert!(out.is_empty());
    reopened.install_history(&grant).unwrap();
    let file = reopened.client().unwrap();
    file.open_file(key, &mut relay, None, &mut out).unwrap();
    assert_eq!(out, CONTENT);
    out.clear();
    file.open_file_offline(key, &mut out).unwrap();
    assert_eq!(out, CONTENT);
    gate.live.set(false);
    assert!(reopened.client().is_err());
    out.clear();
    assert!(file.open_file_offline(key, &mut out).is_err());
    assert!(out.is_empty());
}
