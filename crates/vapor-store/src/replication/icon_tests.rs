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

// A receiver can commit the last facet on a page before the sender
// publishes its session record. Its cursor is already at the relay head.
fn earlier_receiver() -> crate::SqliteConn {
    let conn = crate::SqliteConn::open_in_memory().unwrap();
    conn.exec_batch(crate::SCHEMA_SQL).unwrap();
    conn.execute(
        "INSERT INTO _vapor_meta(key,value) VALUES
             ('sync_account',?1),('sync_watermark_seq','40'),('sync.session_facets','on')",
        &[json!(["https://fixture.invalid", "one"]).to_string().into()],
    )
    .unwrap();
    conn
}

fn earlier_art(conn: &crate::SqliteConn, id: &str, hash: &str) {
    conn.execute(
        "INSERT INTO core_record_facets(kind,entity_id,namespace,value_json,hlc)
         VALUES('session',?1,'session-art',?2,'18800000000000000-1111111111111111')",
        &[id.into(), json!({"icon_sha256":hash}).to_string().into()],
    )
    .unwrap();
}

// spec[verify sync.facets.typed-fields]
#[test]
fn upgrade_recovers_an_icon_behind_the_cursor_without_another_session_write() {
    let bytes = b"session icon from the first page";
    let hash = digest(bytes);
    let conn = earlier_receiver();
    earlier_art(&conn, "s40", &hash);
    let db = VaporStore::from_conn(conn, "reader").unwrap();
    bind(&db);
    let calls = AtomicUsize::new(0);
    for _ in 0..2 {
        let reply = pull(&db, |path| {
            if path == format!("/api/relay/v1/blobs/{hash}") {
                calls.fetch_add(1, Ordering::Relaxed);
                return Ok(bytes.to_vec());
            }
            assert!(path.contains("/sync/pull?sinceSeq=40&"));
            Ok(page(40, vec![]))
        })
        .unwrap();
        assert!(reply.changes.is_empty());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(db.get_blob(&hash).unwrap().unwrap().data, bytes);
        assert_eq!(db.sync_watermark_seq().unwrap(), 40);
        assert_eq!(db.sync_queue_status().unwrap().pending_icons, 0);
        assert_eq!(db.outbox_len().unwrap(), 0);
    }
}

fn idle_at_40(path: &str) -> Result<Vec<u8>, String> {
    assert!(path.contains("/sync/pull?sinceSeq=40&"));
    Ok(page(40, vec![]))
}

#[test]
fn a_newer_page_supersedes_an_old_icon_before_repair() {
    let conn = earlier_receiver();
    let old = digest(b"replaced");
    earlier_art(&conn, "s40", &old);
    let db = VaporStore::from_conn(conn, "reader").unwrap();
    let mut replacement = row(41, json!({"fallback_glyph":"■"}));
    replacement["pk"] = json!(json!(["session", "s40", "session-art"]).to_string());
    replacement["hlc"] = json!("18800000000000001-1111111111111111");
    let reply = pull(&db, |path| {
        assert!(path.contains("/sync/pull?sinceSeq=40&"));
        Ok(page(41, vec![replacement.clone()]))
    })
    .unwrap();
    db.apply_remote_changes(&reply.changes, 1).unwrap();
    pull(&db, |path| {
        assert!(path.contains("/sync/pull?sinceSeq=41&"));
        Ok(page(41, vec![]))
    })
    .unwrap();
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 0);
}

#[test]
fn a_switched_binding_neither_scans_nor_takes_the_writer_lock() {
    let conn = earlier_receiver();
    earlier_art(&conn, "first", &digest(b"other account"));
    let db = VaporStore::from_conn(conn, "reader").unwrap();
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "UPDATE _vapor_meta SET value='another' WHERE key='sync_account';
         PRAGMA query_only=ON;",
        )
        .unwrap();
    pull(&db, idle_at_40).unwrap();
}

#[test]
fn a_scan_never_requests_local_invalid_or_cached_values() {
    let conn = earlier_receiver();
    let hash = digest(b"not requested");
    for id in [
        "bad-json",
        "foreign",
        "own",
        "pending",
        "deleted",
        "broken-clock",
        "bad-key",
    ] {
        earlier_art(&conn, id, &hash);
    }
    earlier_art(&conn, "wrong-type", &hash.to_uppercase());
    earlier_art(&conn, "present", &digest(b"available"));
    conn.execute(
        "UPDATE core_record_facets SET hlc=?1 WHERE entity_id='own'",
        &[format!(
            "18800000000000000-{}",
            crate::normalize_device_hex16("reader")
        )
        .into()],
    )
    .unwrap();
    conn.exec_batch(
        r#"
        UPDATE core_record_facets SET namespace='other' WHERE entity_id='foreign';
        UPDATE core_record_facets SET value_json=NULL WHERE entity_id='deleted';
        UPDATE core_record_facets SET value_json='{' WHERE entity_id='bad-json';
        UPDATE core_record_facets SET hlc='?' WHERE entity_id='broken-clock';
        UPDATE core_record_facets SET entity_id='bad key' WHERE entity_id='bad-key';
        INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc)
         VALUES('core','core_record_facets','["session","pending","session-art"]','upsert',
                '18800000000000001-1111111111111111');
    "#,
    )
    .unwrap();
    let db = VaporStore::from_conn(conn, "reader").unwrap();
    db.put_blob("image/png", b"available", 1).unwrap();
    pull(&db, idle_at_40).unwrap();
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 0);
    assert_eq!(db.outbox_len().unwrap(), 1);
}

#[test]
fn discovery_and_its_checkpoint_roll_back_together_and_resume_on_the_same_entity() {
    let conn = earlier_receiver();
    // 64 unrelated namespaces on a single session fill one page.
    conn.exec_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<64)
        INSERT INTO core_record_facets(kind,entity_id,namespace,value_json,hlc)
        SELECT 'session','s40',printf('a%03d',i),'{}','18800000000000000-1111111111111111' FROM n;",
    )
    .unwrap();
    let hash = digest(b"on page two");
    earlier_art(&conn, "s40", &hash);
    earlier_art(&conn, "s41", &hash);
    let db = VaporStore::from_conn(conn, "reader").unwrap();
    pull(&db, idle_at_40).unwrap();
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER stop_checkpoint BEFORE UPDATE ON _vapor_meta
        WHEN NEW.key='legacy_icon_scan' BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(pull(&db, idle_at_40).unwrap_err().contains("interrupted"));
    assert_eq!(db.sync_queue_status().unwrap().pending_icons, 0);
    {
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .exec_batch("DROP TRIGGER stop_checkpoint")
            .unwrap();
        guard.conn.with_tx(crate::migrate_schema).unwrap();
    }
    let calls = AtomicUsize::new(0);
    for _ in 0..2 {
        pull(&db, |path| {
            if path.ends_with(&hash) {
                calls.fetch_add(1, Ordering::Relaxed);
                Err("relay returned HTTP 404".into())
            } else {
                idle_at_40(path)
            }
        })
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(db.sync_queue_status().unwrap().pending_icons, 1);
        assert_eq!(db.sync_watermark_seq().unwrap(), 40);
    }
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
