// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use vapor_files::sealed::Epoch;
use vapor_store::sealed::fixture;

struct Peer {
    reply: Reply,
    target: Option<(String, Value, usize)>,
}
impl RelayHttp for Peer {
    fn post(&mut self, path: &str, body: &[u8], max_reply: usize) -> Result<Reply> {
        self.target = Some((
            path.into(),
            serde_json::from_slice(body).unwrap(),
            max_reply,
        ));
        Ok(std::mem::take(&mut self.reply))
    }
}

fn anchor(reader: &Reader<'_>) -> Anchor {
    let (group, epoch) = reader.group_and_epoch();
    Anchor {
        epoch: Epoch { group, epoch },
        root: [1; 32],
        transfer: [2; 32],
    }
}

fn store(reader: &Reader<'_>) -> VaporStore {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    db.bind_sync_account("https://fixture.invalid", "fixture")
        .unwrap();
    db.pin_sealed_head(reader, None).unwrap();
    db
}

fn response(body: Value) -> Reply {
    Reply {
        status: 200,
        body: serde_json::to_vec(&body).unwrap(),
        ..Reply::default()
    }
}

#[test]
fn refuses_unrequested_hashes_and_unrelated_or_ambiguous_receipts() {
    let (chain, keys, _) = fixture::cutover_pair();
    let reader = Reader::new(&chain, &keys).unwrap();
    let a = anchor(&reader);
    let mut peer = Peer {
        reply: Reply::default(),
        target: None,
    };
    let db = store(&reader);
    let mut http = FilesHttp::new(&mut peer, &a, &reader, &db).unwrap();
    let hashes = [[1; 32], [2; 32]];
    for missing in [
        vec![hex([3; 32])],
        vec![hex([1; 32]); 2],
        vec!["A".repeat(64)],
    ] {
        http.http.reply = response(json!({"missing":missing}));
        assert_eq!(http.missing(&hashes), Err(Error::Invalid));
    }
    http.http.reply = response(json!({"missing":[]}));
    http.http.reply.body = br#"{"missing":[],"missing":[]}"#.to_vec();
    assert_eq!(http.missing(&hashes), Err(Error::Invalid));
    http.http.reply = response(json!({"transfer":hex(a.transfer),"root":hex([3;32])}));
    assert_eq!(http.commit(&a), Err(Error::Changed));
    http.http.reply = response(json!({"transfer":hex(a.transfer),"root":hex(a.root)}));
    assert!(http.commit(&a).is_ok());
    let mut swapped = a;
    swapped.transfer = [3; 32];
    assert_eq!(http.commit(&swapped), Err(Error::Denied));
    assert_eq!(http.missing(&[[1; 32]; MAX_REFS + 1]), Err(Error::Limit));
    swapped.epoch.group = [4; 32];
    assert!(matches!(
        FilesHttp::new(&mut peer, &swapped, &reader, &db),
        Err(Error::Denied)
    ));
}

#[test]
fn invalid_wire_shapes_cannot_confirm_or_reserve_a_transfer() {
    let (chain, keys, _) = fixture::cutover_pair();
    let reader = Reader::new(&chain, &keys).unwrap();
    let db = store(&reader);
    let a = anchor(&reader);
    let mut peer = Peer {
        reply: Reply::default(),
        target: None,
    };
    let mut files = FilesHttp::new(&mut peer, &a, &reader, &db).unwrap();
    let id = "11111111-1111-4111-8111-111111111111";
    let upload = [Upload {
        hash: [7; 32],
        refs: vec![],
        bytes: 35,
    }];
    files.http.reply = response(json!([hex(a.transfer), hex(a.root)]));
    assert_eq!(files.commit(&a), Err(Error::Invalid));
    files.http.reply = response(json!([[]]));
    assert_eq!(files.missing(&[[7; 32]]), Err(Error::Invalid));
    files.http.reply = response(json!([id]));
    assert_eq!(files.generation(&a), Err(Error::Invalid));
    for body in [
        json!([id, [], null]),
        json!({"generation":id, "missing":[]}),
        json!({"generation":id, "missing":[], "expiresAt":null, "extra":true}),
    ] {
        files.http.reply = response(body);
        assert_eq!(files.reserve(&upload), Err(Error::Invalid));
    }
    for expires in [json!(null), json!(4)] {
        files.http.reply = response(json!({"missing":[], "expiresAt":expires, "generation":id}));
        files.reserve(&upload).unwrap();
    }
}

#[test]
fn historical_reads_bind_the_root_and_generation_and_reject_write_paths() {
    let (chain, keys, _) = fixture::cutover_pair();
    let reader = Reader::new(&chain, &keys).unwrap();
    let mut a = anchor(&reader);
    a.epoch.epoch = [9; 32];
    let content = Object {
        bytes: vec![2; 32],
        refs: vec![],
    };
    let hash = content.digest();
    let physical = "11111111-1111-4111-8111-111111111111";
    let id = generation(physical).unwrap();
    let mut peer = Peer {
        reply: Reply::default(),
        target: None,
    };
    let db = store(&reader);
    let mut http = FilesHttp::new(&mut peer, &a, &reader, &db).unwrap();
    assert_eq!(http.commit(&a), Err(Error::Denied));
    assert_eq!(http.put(hash, &content), Err(Error::Denied));
    assert!(http.http.target.is_none());
    let ok = || Reply {
        status: 200,
        body: content.bytes.clone(),
        ..Reply::default()
    };
    http.http.reply = ok();
    assert_eq!(http.readback(&a, id, hash, 32).err(), Some(Error::Changed));
    http.http.reply = Reply {
        generation: Some(physical.into()),
        ..ok()
    };
    assert!(http.readback(&a, id, hash, 32).unwrap().1 == content);
    let (path, sent, limit) = http.http.target.take().unwrap();
    assert_eq!(path, format!("{PREFIX}get"));
    assert_eq!(limit, 32);
    assert_eq!(sent["historicalRoot"], hex(a.root));
    assert_eq!(
        sent["readback"],
        json!({"root":hex(a.root),"generation":physical})
    );
    http.http.reply = Reply {
        refs: vec![hex([3; 32]), hex([1; 32])],
        ..ok()
    };
    assert_eq!(http.get(hash, 32).err(), Some(Error::Invalid));
    http.http.reply = ok();
    assert_eq!(http.get([7; 32], 32).err(), Some(Error::Invalid));
    http.http.reply = ok();
    assert_eq!(http.get(hash, 31).err(), Some(Error::Limit));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn only_canonical_identifiers_round_trip(random in any::<Digest>(), candidate in ".{0,80}") {
        prop_assert_eq!(decode::<32>(&hex(random)).unwrap(), random);
        let mut id: Generation = random[..16].try_into().unwrap();
        id[6] = (id[6] & 0x0f) | 0x40;
        id[8] = (id[8] & 0x3f) | 0x80;
        prop_assert_eq!(generation(&uuid(id)).unwrap(), id);
        if let Ok(n) = generation(&candidate) {
            prop_assert_eq!(uuid(n), candidate.as_str());
        }
        if let Ok(h) = decode::<32>(&candidate) {
            prop_assert_eq!(hex(h), candidate);
        }
    }
}

#[test]
fn file_http_requires_a_signed_cutover() {
    let (chain, keys, _) = fixture::pair();
    let reader = Reader::new(&chain, &keys).unwrap();
    let db = store(&reader);
    let mut peer = Peer {
        reply: Reply::default(),
        target: None,
    };
    assert!(matches!(
        FilesHttp::new(&mut peer, &anchor(&reader), &reader, &db),
        Err(Error::Denied)
    ));
}
