// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::{Field, Role, http::Reply};
use super::*;
use serde_json::{Value, json};
use std::{cell::Cell, collections::VecDeque};
use vapor_device::ServedAt;
use vapor_files::FileId;
use vapor_store::sealed::fixture;

const NOW: u64 = 100;
struct Gate(Cell<bool>);
impl Policy for Gate {
    fn qualified(&self, _: &Reader<'_>) -> bool {
        self.0.get()
    }
    fn role(&self) -> Role {
        Role::Desktop
    }
    fn may_publish(&self, _: &FileId) -> bool {
        false
    }
}

fn bind(db: &VaporStore, reader: &Reader<'_>) {
    db.bind_sync_account("https://fixture.invalid", "fixture")
        .unwrap();
    db.pin_sealed_head(reader, None).unwrap();
}

fn store(reader: &Reader<'_>) -> VaporStore {
    let db = VaporStore::open_in_memory("sealed").unwrap();
    bind(&db, reader);
    db
}

fn field(writer: &Writer<'_>, ms: u64) -> Field {
    Field {
        namespace: "personal".into(),
        table_name: "mission".into(),
        pk: "1".repeat(64),
        col_name: "note".into(),
        col_hlc: format!("{ms:013}0000-{}", writer.stamp_suffix()),
        blob_refs: vec![],
    }
}

fn queue(db: &VaporStore, writer: &Writer<'_>, n: u64) -> Vec<Item> {
    (1..=n)
        .map(|ms| {
            db.queue_sealed_field(writer, field(writer, ms), b"local note")
                .unwrap()
        })
        .collect()
}

fn reply(value: Value) -> Result<Reply> {
    Ok(Reply {
        status: 200,
        body: serde_json::to_vec(&value).unwrap(),
        ..Reply::default()
    })
}

fn page(writer: &Writer<'_>, start: u64, items: &[Item], head: u64) -> Value {
    let changes: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, item)| json!({"server_seq": start + i as u64, "item": item}))
        .collect();
    json!({"group_id":writer.group_id(), "head":writer.head(), "head_seq":head,
            "relay_time_ms":NOW, "changes":changes})
}

fn receipts(writer: &Writer<'_>, start: u64, items: &[Item]) -> Value {
    let receipts: Vec<_> = items.iter().enumerate().map(|(i, item)| {
        json!({"ictr": item.ictr, "server_seq": start + i as u64, "hash":item.hash()})
    }).collect();
    json!({"group_id":writer.group_id(), "head":writer.head(), "head_seq":start + items.len() as u64 - 1,
           "relay_time_ms":NOW, "receipts":receipts})
}

type Call = (&'static str, Value, Result<Reply>);

fn pull(since: u64, response: Result<Reply>) -> Call {
    (PULL, json!({"since_seq":since, "limit":40}), response)
}

fn push(items: &[Item], response: Result<Reply>) -> Call {
    (PUSH, json!({"items":items}), response)
}

struct Script(VecDeque<Call>);
impl RelayHttp for Script {
    fn post(&mut self, path: &str, body: &[u8], max: usize) -> Result<Reply> {
        let (expected, request, reply) = self.0.pop_front().expect("unexpected network request");
        assert_eq!(path, expected);
        assert_eq!(max, 512 * 1024);
        assert!(body.len() <= max);
        assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), request);
        reply
    }
}

fn step<const N: usize>(client: &JournalSync<'_>, now: u64, calls: [Call; N]) -> Result<SyncStep> {
    let mut script = Script(calls.into());
    let outcome = client.step(&mut script, now);
    assert!(script.0.is_empty());
    outcome
}

// spec[verify files.placement.by-kind]
#[test]
fn ordinary_sync_cannot_publish_a_staged_file_after_permission_changed() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let ads = [a.advertise(), b.advertise()];
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client = JournalSync::new(&db, &a, &gate, &ads).unwrap();
    let mut file = field(&a, NOW);
    file.table_name = "file".into();
    file.col_name = "manifest".into();
    file.blob_refs.push("e".repeat(64));
    let pending = db.queue_sealed_field(&a, file, b"staged").unwrap();
    let first = step(&client, NOW, [pull(0, reply(page(&a, 1, &[], 0)))]).unwrap();
    assert_eq!((first.pushed, first.journal.pending), (0, 1));
    assert!(!first.more);
    assert_eq!(db.pending_sealed(&a, 1).unwrap(), [pending]);
}

// spec[verify files.placement.by-kind]
#[test]
fn an_ordinary_push_stops_at_a_mission_or_forum_attachment() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let ads = [a.advertise(), b.advertise()];
    let gate = Gate(Cell::new(true));
    for table in ["mission", "forum_post", "forum_thread"] {
        let db = store(a.reader());
        let client = JournalSync::new(&db, &a, &gate, &ads).unwrap();
        let first = queue(&db, &a, 1);
        let mut attachment = field(&a, 2);
        attachment.table_name = table.into();
        attachment.col_name = "attachment".into();
        attachment.blob_refs.push("e".repeat(64));
        let pending = db.queue_sealed_field(&a, attachment, b"staged").unwrap();
        let tail = db.queue_sealed_field(&a, field(&a, 3), b"tail").unwrap();
        let outcome = step(
            &client,
            NOW,
            [
                pull(0, reply(page(&a, 1, &[], 0))),
                push(&first, reply(receipts(&a, 1, &first))),
                pull(0, reply(page(&a, 1, &first, 1))),
            ],
        )
        .unwrap();
        assert_eq!(outcome.pushed, 1);
        assert_eq!(db.pending_sealed(&a, 2).unwrap(), [pending, tail]);
    }
}

// spec[verify crypto.sync.column-sealed]
#[test]
fn concurrent_writer_delays_last_echo_and_an_empty_poll_releases_the_held_value() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let ads = [a.advertise(), b.advertise()];
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client = JournalSync::new(&db, &a, &gate, &ads).unwrap();
    let items = queue(&db, &a, 41);
    let future = b
        .seal(field(&b, 500_000), b"later", 1, &"0".repeat(64))
        .unwrap();
    let mut log = vec![future.clone()];
    log.extend(items.clone());
    assert_eq!(
        step(&client, NOW, [pull(0, reply(page(&a, 1, &log[..41], 41)))]),
        Err(Error::Invalid)
    );
    let first = step(
        &client,
        NOW,
        [
            pull(0, reply(page(&a, 1, &[], 0))),
            push(&items[..40], reply(receipts(&a, 2, &items[..40]))),
            pull(0, reply(page(&a, 1, &log[..40], 41))),
        ],
    )
    .unwrap();
    assert!(first.more);
    assert_eq!((first.pushed, first.pulled, first.head_seq), (40, 40, 41));
    assert_eq!(
        (
            first.journal.cursor,
            first.journal.pending,
            first.journal.held
        ),
        (40, 2, 1)
    );
    let second = step(
        &client,
        NOW,
        [
            pull(40, reply(page(&a, 41, &log[40..41], 41))),
            push(&items[40..], reply(receipts(&a, 42, &items[40..]))),
            pull(41, reply(page(&a, 42, &log[41..], 42))),
        ],
    )
    .unwrap();
    assert!(!second.more);
    assert_eq!(
        (second.pushed, second.pulled, second.journal.pending),
        (1, 2, 0)
    );
    assert_eq!(
        db.sealed_winner(a.reader(), &future.field)
            .unwrap()
            .as_ref(),
        items.last()
    );
    let release = step(&client, 500_000, [pull(42, reply(page(&a, 43, &[], 42)))]).unwrap();
    assert_eq!((release.journal.cursor, release.journal.held), (42, 0));
    let phone = store(b.reader());
    let observer = JournalSync::read_only(&phone, b.reader(), &gate, &ads).unwrap();
    for (start, end) in [(0, 40), (40, 42)] {
        let r = step(
            &observer,
            500_000,
            [pull(
                start,
                reply(page(&b, start + 1, &log[start as usize..end], 42)),
            )],
        )
        .unwrap();
        assert_eq!(r.more, end < 42);
        assert_eq!(r.journal.cursor, end as u64);
    }
    for (store, reader) in [(&db, a.reader()), (&phone, b.reader())] {
        assert_eq!(
            store.sealed_winner(reader, &future.field).unwrap().as_ref(),
            Some(&future)
        );
        assert_eq!(store.sync_watermark_seq().unwrap(), 0);
        assert_eq!(store.outbox_len().unwrap(), 0);
    }
}

#[test]
fn a_full_page_of_maximum_size_attachment_fields_fits_both_directions() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let gate = Gate(Cell::new(true));
    let db = store(writer.reader());
    let client =
        JournalSync::new(&db, &writer, &gate, &[writer.advertise(), peer.advertise()]).unwrap();
    let items: Vec<_> = (1..=40)
        .map(|ms| {
            let mut target = field(&writer, ms);
            target.table_name = "forum_thread".into();
            target.col_name = "attachment".into();
            target.blob_refs = (1..=64).map(|n| format!("{n:064x}")).collect();
            db.queue_sealed_field(&writer, target, &[7; 4096]).unwrap()
        })
        .collect();
    // These synthetic worst-case fields have no backing objects. Exercise
    // the wire bounds directly, without granting a generic poll permission.
    let mut http = Script(
        [
            push(&items, reply(receipts(&writer, 1, &items))),
            pull(0, reply(page(&writer, 1, &items, 40))),
        ]
        .into(),
    );
    let accepted = client.push(&mut http, 0, &items).unwrap();
    let result = client.pull(&mut http, NOW, 0, Some(&accepted)).unwrap();
    assert!(http.0.is_empty());
    assert_eq!(
        (
            accepted.receipts.len(),
            result.pulled,
            result.journal.pending
        ),
        (40, 40, 0)
    );
}

#[test]
fn interruption_replays_exact_bytes_and_an_echo_after_rotation_recovers_an_old_push() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let ads = [writer.advertise(), peer.advertise()];
    let gate = Gate(Cell::new(true));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.db");
    let items = {
        let db = VaporStore::open(&path, "sealed").unwrap();
        bind(&db, writer.reader());
        let items = queue(&db, &writer, 1);
        let client = JournalSync::new(&db, &writer, &gate, &ads).unwrap();
        assert_eq!(
            step(
                &client,
                NOW,
                [
                    pull(0, reply(page(&writer, 1, &[], 0))),
                    push(&items, Err(Error::Transport)),
                ]
            ),
            Err(Error::Transport)
        );
        items
    };
    let db = VaporStore::open(&path, "sealed").unwrap();
    let client = JournalSync::new(&db, &writer, &gate, &ads).unwrap();
    assert_eq!(
        step(
            &client,
            NOW,
            [
                pull(0, reply(page(&writer, 1, &[], 0))),
                push(&items, reply(receipts(&writer, 1, &items))),
                pull(0, Err(Error::Transport)),
            ]
        ),
        Err(Error::Transport)
    );
    assert_eq!(db.pending_sealed(&writer, 40).unwrap(), items);
    let next = writer.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let current = Writer::new(&next, &a).unwrap();
    db.pin_sealed_head(current.reader(), Some(&writer.head()))
        .unwrap();
    assert_eq!(step(&client, NOW, []), Err(Error::Denied));
    assert!(JournalSync::new(&db, &current, &gate, &ads).is_err());
    let updated = [
        current.advertise(),
        Writer::new(&next, &b).unwrap().advertise(),
    ];
    let after = JournalSync::new(&db, &current, &gate, &updated).unwrap();
    let result = step(&after, NOW, [pull(0, reply(page(&current, 1, &items, 1)))]).unwrap();
    assert_eq!(
        (result.pushed, result.journal.cursor, result.journal.pending),
        (0, 1, 0)
    );
}

// Serde structs accept positional arrays as well as maps. The protocol
// admits named objects only, including each change, item, and receipt.
#[test]
fn refuses_positional_and_duplicate_fields_at_every_envelope_boundary() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client = JournalSync::new(&db, &a, &gate, &[a.advertise(), b.advertise()]).unwrap();
    let items = queue(&db, &a, 1);
    let one = &items[0];
    let f = &one.field;
    let good = page(&a, 1, &items, 1);
    let positional = json!([a.group_id(), a.head(), 1, NOW, good["changes"]]);
    let mut change = good.clone();
    change["changes"][0] = json!([1, one]);
    let mut item = good.clone();
    item["changes"][0]["item"] = json!([
        one.group_id,
        one.key_epoch,
        one.head,
        one.author,
        one.ictr,
        one.prev,
        f,
        one.ciphertext,
        one.sig
    ]);
    let mut field = good.clone();
    field["changes"][0]["item"]["field"] = json!([
        f.namespace,
        f.table_name,
        f.pk,
        f.col_name,
        f.col_hlc,
        f.blob_refs
    ]);
    for wrong in [positional, change, item, field] {
        assert_eq!(
            step(&client, NOW, [pull(0, reply(wrong))]),
            Err(Error::Invalid)
        );
    }
    let duplicate = good
        .to_string()
        .replace("\"server_seq\":1", "\"server_seq\":1,\"server_seq\":1");
    assert_ne!(good.to_string(), duplicate);
    let bad = Reply {
        status: 200,
        body: duplicate.into_bytes(),
        ..Reply::default()
    };
    assert_eq!(step(&client, NOW, [pull(0, Ok(bad))]), Err(Error::Invalid));
    let mut ack = receipts(&a, 1, &items);
    ack["receipts"][0] = json!([1, one.hash(), 1]);
    assert_eq!(
        step(
            &client,
            NOW,
            [
                pull(0, reply(page(&a, 1, &[], 0))),
                push(&items, reply(ack))
            ]
        ),
        Err(Error::Invalid)
    );
    assert_eq!(db.pending_sealed(&a, 1).unwrap(), items);
}

#[test]
fn malformed_or_stale_pages_cannot_commit_a_valid_prefix() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client =
        JournalSync::read_only(&db, a.reader(), &gate, &[a.advertise(), b.advertise()]).unwrap();
    let items = queue(&store(b.reader()), &b, 2);
    let good = page(&a, 1, &items, 2);
    for (path, replacement, error) in [
        ("/group_id", json!("wrong"), Error::Denied),
        ("/head", json!("old"), Error::Changed),
        ("/head_seq", json!(MAX_SEQ + 1), Error::Invalid),
        ("/head_seq", json!(1), Error::Invalid),
        ("/relay_time_ms", json!(MAX_MS + 1), Error::Invalid),
        ("/changes/0/server_seq", json!(0), Error::Invalid),
        ("/changes/1/server_seq", json!(1), Error::Invalid),
        ("/changes/1/server_seq", json!(3), Error::Invalid),
        ("/changes/1/item/sig", json!("Z".repeat(86)), Error::Invalid),
        (
            "/changes/1/item/field/col_name",
            json!("replaced"),
            Error::Invalid,
        ),
        ("/changes", json!([]), Error::Invalid),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(path).unwrap() = replacement;
        assert_eq!(
            step(&client, NOW, [pull(0, reply(bad))]),
            Err(error),
            "{path}"
        );
        assert_eq!(
            db.sealed_progress(a.reader()).unwrap(),
            SealedProgress::default()
        );
    }
    let mut extra = good.clone();
    extra["changes"][1]["unexpected"] = json!(false);
    let bytes = serde_json::to_vec(&good).unwrap();
    for (response, error) in [
        (reply(extra), Error::Invalid),
        (
            Ok(Reply {
                status: 200,
                body: bytes.clone(),
                generation: Some("foreign".into()),
                ..Reply::default()
            }),
            Error::Invalid,
        ),
        (
            Ok(Reply {
                status: 200,
                body: bytes.clone(),
                refs: vec!["unknown".into()],
                ..Reply::default()
            }),
            Error::Invalid,
        ),
        (
            Ok(Reply {
                status: 200,
                body: vec![0; MAX_BODY + 1],
                ..Reply::default()
            }),
            Error::Limit,
        ),
        (
            Ok(Reply {
                status: 200,
                body: bytes[..bytes.len() - 1].to_vec(),
                ..Reply::default()
            }),
            Error::Invalid,
        ),
        (
            Ok(Reply {
                status: 403,
                body: bytes.clone(),
                ..Reply::default()
            }),
            Error::Denied,
        ),
        (
            Ok(Reply {
                status: 409,
                body: bytes.clone(),
                ..Reply::default()
            }),
            Error::Changed,
        ),
        (
            Ok(Reply {
                status: 503,
                body: bytes.clone(),
                ..Reply::default()
            }),
            Error::Transport,
        ),
    ] {
        assert_eq!(step(&client, NOW, [pull(0, response)]), Err(error));
    }
    assert_eq!(db.sealed_winner(a.reader(), &items[0].field).unwrap(), None);
    let result = step(&client, NOW, [pull(0, reply(good))]).unwrap();
    assert_eq!(result.journal.cursor, 2);
    assert_eq!(
        step(&client, NOW, [pull(2, reply(page(&a, 1, &[], 1)))]),
        Err(Error::Invalid)
    );
    assert_eq!(db.sealed_progress(a.reader()).unwrap().cursor, 2);
}

#[test]
fn malformed_or_unconfirmed_push_receipts_leave_all_pending_items_recoverable() {
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client = JournalSync::new(&db, &a, &gate, &[a.advertise(), b.advertise()]).unwrap();
    let items = queue(&db, &a, 2);
    let initial = || pull(0, reply(page(&a, 1, &[], 0)));
    for (path, replacement, error) in [
        ("/receipts", json!([]), Error::Invalid),
        ("/receipts/0/server_seq", json!(0), Error::Invalid),
        ("/receipts/1/server_seq", json!(1), Error::Invalid),
        ("/receipts/1/server_seq", json!(3), Error::Invalid),
        ("/receipts/1/hash", json!(items[0].hash()), Error::Invalid),
        ("/receipts/1/ictr", json!(1), Error::Invalid),
        ("/group_id", json!("other"), Error::Denied),
        ("/head", json!("old"), Error::Changed),
        ("/head_seq", json!(MAX_SEQ + 1), Error::Invalid),
        ("/relay_time_ms", json!(-1), Error::Invalid),
    ] {
        let mut bad = receipts(&a, 1, &items);
        *bad.pointer_mut(path).unwrap() = replacement;
        assert_eq!(
            step(&client, NOW, [initial(), push(&items, reply(bad))]),
            Err(error),
            "{path}"
        );
        assert_eq!(db.pending_sealed(&a, 2).unwrap(), items);
    }
    // A valid peer item occupies the first claimed position. Also try
    // inflating the receipt positions while echoing valid local writes.
    let peer = b.seal(field(&b, 5), b"other", 1, &"0".repeat(64)).unwrap();
    for (ack, echo, error) in [
        (
            receipts(&a, 1, &items),
            page(&a, 1, &[peer], 2),
            Error::Changed,
        ),
        (
            receipts(&a, 2, &items),
            page(&a, 1, &items, 3),
            Error::Changed,
        ),
        (receipts(&a, 1, &items), page(&a, 1, &[], 0), Error::Invalid),
    ] {
        assert_eq!(
            step(
                &client,
                NOW,
                [initial(), push(&items, reply(ack)), pull(0, reply(echo))]
            ),
            Err(error)
        );
        assert_eq!(db.sealed_progress(a.reader()).unwrap().cursor, 0);
        assert_eq!(db.pending_sealed(&a, 2).unwrap(), items);
    }
    let accepted = step(&client, NOW, [pull(0, reply(page(&a, 1, &items, 2)))]).unwrap();
    assert_eq!(
        (
            accepted.journal.cursor,
            accepted.journal.pending,
            accepted.pushed
        ),
        (2, 0, 0)
    );
}

struct DuringPull<F> {
    action: F,
    body: Value,
}
impl<F: FnMut()> RelayHttp for DuringPull<F> {
    fn post(&mut self, path: &str, _: &[u8], _: usize) -> Result<Reply> {
        assert_eq!(path, PULL);
        (self.action)();
        reply(self.body.clone())
    }
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn check_every_signed_member_and_recheck_the_pin_and_policy_after_io() {
    let (chain, a, b) = fixture::cutover_pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let ads = [writer.advertise(), peer.advertise()];
    let gate = Gate(Cell::new(false));
    let db = store(writer.reader());
    let local = queue(&db, &writer, 1);
    assert!(JournalSync::new(&db, &writer, &gate, &ads).is_err());
    gate.0.set(true);
    for invalid in [
        vec![writer.advertise()],
        vec![writer.advertise(), writer.advertise()],
    ] {
        assert!(JournalSync::new(&db, &writer, &gate, &invalid).is_err());
    }
    let client = JournalSync::new(&db, &writer, &gate, &ads).unwrap();
    let observer = JournalSync::read_only(&db, writer.reader(), &gate, &ads).unwrap();
    let read = step(&observer, NOW, [pull(0, reply(page(&writer, 1, &[], 0)))]).unwrap();
    assert_eq!(
        (read.pushed, read.journal.pending, read.more),
        (0, 1, false)
    );
    let denied = Ok(Reply {
        status: 403,
        ..Reply::default()
    });
    assert_eq!(
        step(
            &client,
            NOW,
            [
                pull(0, reply(page(&writer, 1, &[], 0))),
                push(&local, denied)
            ]
        ),
        Err(Error::Denied)
    );
    let updates = page(&writer, 1, &queue(&store(peer.reader()), &peer, 1), 1);
    let mut revoked = DuringPull {
        action: || gate.0.set(false),
        body: updates.clone(),
    };
    assert_eq!(client.step(&mut revoked, NOW), Err(Error::Denied));
    assert_eq!(db.sealed_progress(writer.reader()).unwrap().cursor, 0);
    gate.0.set(true);
    let next = writer.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let current = Writer::new(&next, &a).unwrap();
    let mut rotated = DuringPull {
        action: || {
            db.pin_sealed_head(current.reader(), Some(&writer.head()))
                .unwrap()
        },
        body: updates,
    };
    assert_eq!(client.step(&mut rotated, NOW), Err(Error::Denied));
    let current_ads = [
        current.advertise(),
        Writer::new(&next, &b).unwrap().advertise(),
    ];
    let fresh = JournalSync::new(&db, &current, &gate, &current_ads).unwrap();
    assert_eq!(
        step(&fresh, NOW, [pull(0, reply(page(&current, 1, &[], 0)))]),
        Err(Error::Changed)
    );
    assert_eq!(
        db.sealed_recovery(current.reader(), &current.author(), 0, 1)
            .unwrap(),
        local
    );
}

#[cfg(feature = "sealed-http")]
#[test]
fn reject_credentials_for_another_store_even_if_both_stores_have_the_same_reader() {
    use super::super::http::AuthenticatedHttp;
    let (chain, a, b) = fixture::cutover_pair();
    let a = Writer::new(&chain, &a).unwrap();
    let b = Writer::new(&chain, &b).unwrap();
    let gate = Gate(Cell::new(true));
    let db = store(a.reader());
    let client = JournalSync::new(&db, &a, &gate, &[a.advertise(), b.advertise()]).unwrap();
    let other = VaporStore::open_in_memory("other").unwrap();
    other
        .bind_sync_account("https://fixture.invalid", "other")
        .unwrap();
    other.pin_sealed_head(a.reader(), None).unwrap();
    let mut http = AuthenticatedHttp::new(
        &other,
        "https://fixture.invalid",
        "other",
        &format!("vpt_{}", "0".repeat(64)),
        a.reader(),
    )
    .unwrap();
    assert_eq!(http.check_binding(&db, a.reader()), Err(Error::Denied));
    assert_eq!(client.step(&mut http, NOW), Err(Error::Denied));
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn advertisements_alone_cannot_start_the_sealed_pilot() {
    let (chain, a, b) = fixture::pair();
    let writer = Writer::new(&chain, &a).unwrap();
    let peer = Writer::new(&chain, &b).unwrap();
    let db = store(writer.reader());
    let ads = [writer.advertise(), peer.advertise()];
    assert!(writer.reader().all_support_sealing(&ads));
    assert!(JournalSync::new(&db, &writer, &Gate(Cell::new(true)), &ads).is_err());
}

// spec[verify crypto.sync.column-sealed]
#[test]
fn a_local_only_edit_is_copied_once_after_review_and_does_not_stall_the_new_writer() {
    let (chain, a, b) = fixture::cutover_pair();
    let old = Writer::new(&chain, &a).unwrap();
    let next = old.rotate(fixture::clock(4), ServedAt(4)).unwrap();
    let stalled = Writer::new(&next, &a).unwrap();
    let current = Writer::new(&next, &b).unwrap();
    let ads = [stalled.advertise(), current.advertise()];
    let gate = Gate(Cell::new(true));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("review.db");
    let (original, copy) = {
        let db = VaporStore::open(&path, "sealed").unwrap();
        bind(&db, old.reader());
        let original = queue(&db, &old, 1).remove(0);
        db.pin_sealed_head(current.reader(), Some(&old.head()))
            .unwrap();
        let fresh = JournalSync::new(&db, &current, &gate, &ads).unwrap();
        let read = JournalSync::read_only(&db, current.reader(), &gate, &ads).unwrap();
        let unchanged = step(&fresh, NOW, [pull(0, reply(page(&current, 1, &[], 0)))]).unwrap();
        assert_eq!(
            (unchanged.pushed, unchanged.journal.pending, unchanged.more),
            (0, 1, false)
        );
        assert_eq!(read.reissue_reviewed(&original, NOW), Err(Error::Denied));
        gate.0.set(false);
        assert_eq!(fresh.reissue_reviewed(&original, NOW), Err(Error::Denied));
        gate.0.set(true);
        let copy = fresh.reissue_reviewed(&original, NOW).unwrap();
        assert_eq!(&*current.reader().open(&copy).unwrap(), b"local note");
        assert_eq!(
            step(
                &fresh,
                NOW,
                [
                    pull(0, reply(page(&current, 1, &[], 0))),
                    push(std::slice::from_ref(&copy), Err(Error::Transport))
                ]
            ),
            Err(Error::Transport)
        );
        (original, copy)
    };

    let db = VaporStore::open(&path, "sealed").unwrap();
    let sync = JournalSync::new(&db, &current, &gate, &ads).unwrap();
    assert_eq!(sync.reissue_reviewed(&original, NOW + 1).unwrap(), copy);
    let later = db
        .queue_sealed_field(&current, field(&current, NOW + 2), b"another edit")
        .unwrap();
    assert_eq!(later.prev, copy.hash());
    let both = [copy, later];
    let result = step(
        &sync,
        NOW + 3,
        [
            pull(0, reply(page(&current, 1, &[], 0))),
            push(&both, reply(receipts(&current, 1, &both))),
            pull(0, reply(page(&current, 1, &both, 2))),
        ],
    )
    .unwrap();
    assert_eq!(
        (result.pushed, result.journal.cursor, result.more),
        (2, 2, false)
    );
    assert_eq!((result.journal.pending, result.journal.reissued), (1, 1));
    assert_eq!(
        db.sealed_recovery(current.reader(), &old.author(), 0, 40)
            .unwrap(),
        [original]
    );
}
