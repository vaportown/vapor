// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

struct Pull<F>(F);

impl<F: Fn(&str) -> Result<Vec<u8>, String> + Sync> ReplicaTransport for Pull<F> {
    async fn call(
        &self,
        method: &str,
        path: &str,
        _body: Vec<u8>,
        _mime: &str,
    ) -> Result<Vec<u8>, String> {
        assert_eq!(method, "GET");
        (self.0)(path)
    }
}

fn pull(
    db: &VaporStore,
    request: impl Fn(&str) -> Result<Vec<u8>, String> + Sync,
) -> Result<ExchangePage, String> {
    let client = Pull(request);
    let mut future = std::pin::pin!(exchange(&client, db, "reader", true, false));
    let Poll::Ready(result) = future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("fixture transport yielded")
    };
    result
}

fn digest(data: &[u8]) -> String {
    crate::hex_encode(&Sha256::digest(data))
}

fn row(seq: i64, value: Value) -> Value {
    json!({"serverSeq":seq,"namespace":"core","table":"core_record_facets",
       "pk":json!(["session",format!("s{seq}"),"session-art"]).to_string(),
       "op":"upsert","hlc":"18800000000000000-1111111111111111","fence":0,
       "envelope":{"value":value},"colHlcs":{}})
}

fn page(head: i64, changes: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"headSeq":head,"watermarkSeq":0,"changes":changes})).unwrap()
}

fn bind(db: &VaporStore) {
    db.bind_sync_account("https://fixture.invalid", "one")
        .unwrap();
}

// spec[verify sync.facets.relay-same]
#[test]
fn a_historical_missing_icon_does_not_block_the_rest_of_a_page() {
    let db = VaporStore::open_in_memory("reader").unwrap();
    bind(&db);
    let hash = digest(b"missing");
    let calls = AtomicUsize::new(0);
    let p = pull(&db, |path| {
        if path.ends_with(&hash) {
            calls.fetch_add(1, Ordering::Relaxed);
            return Err("relay returned HTTP 404".into());
        }
        Ok(page(
            3,
            vec![
                row(1, json!({"icon_sha256":hash})),
                row(2, json!({"icon_sha256":hash})),
                row(3, json!({"accent_hex":"#123456"})),
            ],
        ))
    })
    .unwrap();
    db.apply_remote_changes(&p.changes, 1).unwrap();
    assert_eq!(db.sync_watermark_seq().unwrap(), 3);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(db.get_blob(&hash).unwrap().is_none());
}

#[test]
fn json_is_required_even_when_an_icon_of_the_same_digest_is_unavailable() {
    let db = VaporStore::open_in_memory("reader").unwrap();
    bind(&db);
    let hash = digest(b"42");
    let p = pull(&db, |path| {
        if path.ends_with(&hash) {
            return Err("relay returned HTTP 404".into());
        }
        Ok(page(
            2,
            vec![
                row(1, json!({"icon_sha256":hash})),
                row(
                    2,
                    json!({"_vapor_blob":{"sha256":hash,"bytes":2,"mime":"application/json"}}),
                ),
            ],
        ))
    });
    assert_eq!(p.unwrap_err(), "relay returned HTTP 404");
    assert_eq!(db.sync_watermark_seq().unwrap(), 0);
}

fn force_due(db: &VaporStore) {
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute("UPDATE _vapor_icon_repairs SET retry_at_ms=0", &[])
        .unwrap();
}

fn missing(db: &VaporStore, hashes: &[String]) {
    let p = pull(db, |path| {
        if path.contains("/blobs/") {
            return Err("relay returned HTTP 404".into());
        }
        let rows = hashes
            .iter()
            .enumerate()
            .map(|(i, h)| row((i + 1) as i64, json!({"icon_sha256":h})))
            .collect();
        Ok(page(hashes.len() as i64, rows))
    })
    .unwrap();
    db.apply_remote_changes(&p.changes, 1).unwrap();
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, hashes.len());
}

#[test]
fn empty_authenticated_pull_retries_after_reopen_and_keeps_unverified_misses() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-icon-retry-{}-{}",
        std::process::id(),
        crate::now_ms_system()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("fixture.db");
    let bytes = b"fixture icon";
    let hash = digest(bytes);
    let db = VaporStore::open(&path, "reader").unwrap();
    bind(&db);
    missing(&db, std::slice::from_ref(&hash));
    drop(db);
    let db = VaporStore::open(&path, "reader").unwrap();
    bind(&db);
    let idle = |path: &str| {
        assert!(path.contains("/sync/pull?sinceSeq=1"));
        Ok(page(1, vec![]))
    };
    pull(&db, idle).unwrap();
    force_due(&db);
    let error = pull(&db, |path| {
        assert!(!path.contains("/blobs/"));
        Err("relay returned HTTP 401".into())
    })
    .unwrap_err();
    assert_eq!(error, "relay returned HTTP 401");
    for expected in [1, 2] {
        let start = crate::now_ms_system();
        pull(&db, |path| {
            if !path.ends_with(&hash) {
                return idle(path);
            }
            if expected == 1 {
                return Err("relay returned HTTP 404".into());
            }
            Ok(b"wrong bytes".to_vec())
        })
        .unwrap();
        assert!(db.get_blob(&hash).unwrap().is_none());
        assert_eq!(db.sync_queue_status().unwrap().pending_icons, 1);
        let row = db
            .inner
            .lock()
            .unwrap()
            .conn
            .query("SELECT attempts,retry_at_ms FROM _vapor_icon_repairs", &[])
            .unwrap()
            .remove(0);
        assert_eq!(row.get_u64(0), expected);
        assert!(row.get_u64(1) >= start + (60_000 << expected));
        pull(&db, idle).unwrap();
        force_due(&db);
    }
    pull(&db, |path| {
        if path.ends_with(&hash) {
            Ok(bytes.to_vec())
        } else {
            idle(path)
        }
    })
    .unwrap();
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 0);
    assert_eq!(db.get_blob(&hash).unwrap().unwrap().data, bytes);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_idle_poll_claims_two_due_repairs_at_most_and_never_reuses_another_account() {
    let db = VaporStore::open_in_memory("reader").unwrap();
    bind(&db);
    let hashes = (0..5).map(|i| digest(&[i])).collect::<Vec<_>>();
    missing(&db, &hashes);
    force_due(&db);
    let count = AtomicUsize::new(0);
    let retry = |path: &str| {
        if path.contains("/blobs/") {
            count.fetch_add(1, Ordering::Relaxed);
            Err("relay returned HTTP 404".into())
        } else {
            Ok(page(5, vec![]))
        }
    };
    pull(&db, retry).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 5);
    // Simulate a restore where the account binding was replaced out of band.
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE _vapor_meta SET value='another' WHERE key='sync_account'",
            &[],
        )
        .unwrap();
    pull(&db, retry).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[test]
fn a_suspended_pair_cannot_start_a_due_icon_request() {
    let db = VaporStore::open_in_memory("reader").unwrap();
    bind(&db);
    missing(&db, &[digest(b"missing")]);
    force_due(&db);
    let result = pull(&db, |path| {
        assert!(path.contains("/sync/pull"));
        db.suspend_paired_sync().unwrap();
        Ok(page(1, vec![]))
    });
    assert!(result.is_err());
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 1);
}
