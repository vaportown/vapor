use super::*;
use crate::tests::sample_task;
use serde_json::json;

const T: u64 = 1_765_000_000_000;
const RELEASED_REPLAY: &str = include_str!("released-replay.txt");

fn hello(features: &[&str], relay: Option<u64>) -> RelayHello {
    RelayHello {
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        relay_time: relay.map(RelayTimeMs::from_relay),
    }
}

fn bound(relay: Option<u64>) -> RelayHello {
    hello(&[CLOCK_BOUND_FEATURE], relay)
}

fn now(ms: u64) -> DeviceNowMs {
    DeviceNowMs::from_device(ms)
}

fn stamp(ms: u64, counter: u16) -> String {
    format!("{ms:013}{counter:04}-000000000000000b")
}

fn change(seq: i64, id: &str, ms: u64, counter: u16) -> SyncChange {
    let task = sample_task(id, id, 20);
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": id, "op": "upsert",
        "hlc": stamp(ms, counter), "fence": 0,
        "envelope": serde_json::to_value(task).unwrap(),
    }))
    .unwrap()
}

fn received(change: SyncChange, at: Option<u64>) -> ReceivedChange {
    ReceivedChange {
        change,
        relay_received: at.map(RelayTimeMs::from_relay),
    }
}

fn clock(store: &VaporStore) -> u64 {
    let guard = store.inner.lock().unwrap();
    guard
        .conn
        .query("SELECT value FROM _vapor_meta WHERE key='clock'", &[])
        .unwrap()
        .first()
        .map_or(0, |r| r.get_string(0).parse().unwrap())
}

fn receive(
    store: &VaporStore,
    hello: &RelayHello,
    page: &[ReceivedChange],
    at: u64,
) -> ReceiveReport {
    store.apply_received_changes(hello, page, now(at)).unwrap()
}

// The recorded sequence gives byte-for-byte the dump the released code gave, through the old
// entry point and through a hello that lacks the feature (with and without relay times).
#[test]
fn a_hello_without_clock_bound_merges_as_the_released_build() {
    assert_eq!(
        replay::replay(&|s, c, n| s.apply_remote_changes(c, n)),
        RELEASED_REPLAY
    );
    for (features, relay) in [(&[][..], None), (&["stale_fence", "counter"][..], Some(T))] {
        let hello = hello(features, relay);
        let unflagged = replay::replay(&|s, c, n| {
            let pulled: Vec<ReceivedChange> =
                c.iter().map(|c| received(c.clone(), relay)).collect();
            s.apply_received_changes(&hello, &pulled, now(n))
                .map(|r| r.applied)
        });
        assert_eq!(unflagged, RELEASED_REPLAY);
    }
}

#[test]
fn clock_bound_holds_a_change_stamped_past_the_relay_receive_time() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let report = receive(
        &store,
        &bound(None),
        &[
            received(change(1, "near", T + SKEW_BOUND_MS, 0), Some(T)),
            received(change(2, "far", T + SKEW_BOUND_MS + 1, 0), Some(T)),
        ],
        T,
    );
    assert_eq!((report.held, report.released), (1, 0));
    assert!(matches!(report.state, HoldState::Holding { rows: 1, .. }));
    assert_eq!(report.applied.head_watermark_seq, 2);
    assert!(store.get_task("near").unwrap().is_some());
    assert!(store.get_task("far").unwrap().is_none());
    assert_eq!(clock(&store), (T + SKEW_BOUND_MS) * 10_000);

    // A later page whose receive time brings the held stamp within the bound applies it.
    let report = receive(
        &store,
        &bound(None),
        &[received(change(3, "x", T + 2, 0), Some(T + 2))],
        T + 2,
    );
    assert_eq!((report.held, report.released), (0, 1));
    assert_eq!(report.state, HoldState::Empty);
    assert!(store.get_task("far").unwrap().is_some());
    assert_eq!(store.sync_watermark_seq().unwrap(), 3);
}

// A quiet account: no change arrives, but the hello's relay time releases the held change.
#[test]
fn a_hello_relay_time_releases_held_changes_without_a_page() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    receive(
        &store,
        &bound(None),
        &[received(change(1, "far", T + 3_600_000, 0), Some(T))],
        T,
    );
    assert_eq!(
        receive(&store, &bound(Some(T + 60_000)), &[], T).released,
        0
    );
    let report = receive(&store, &bound(Some(T + 3_600_000 - SKEW_BOUND_MS)), &[], T);
    assert_eq!(report.released, 1);
    assert!(store.get_task("far").unwrap().is_some());
}

#[test]
fn without_any_relay_time_clock_bound_holds_rather_than_trust_the_device_clock() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let report = receive(
        &store,
        &bound(None),
        &[received(change(1, "a", T, 0), None)],
        T,
    );
    assert_eq!(report.held, 1);
    assert!(store.get_task("a").unwrap().is_none());
    assert_eq!(receive(&store, &bound(Some(T)), &[], T).released, 1);
    assert!(store.get_task("a").unwrap().is_some());
}

// The cap is max(device now, relay time) + bound: a slow device still adopts a stamp the
// relay accepts, a fast device never pulls the cap below its own clock, and the exact edge
// is adopted.
#[test]
fn adoption_is_capped_at_the_later_of_device_and_relay_time_plus_the_bound() {
    let slow = VaporStore::open_in_memory("host-a").unwrap();
    let stamp_ms = T + SKEW_BOUND_MS - 1;
    receive(
        &slow,
        &bound(None),
        &[received(change(1, "a", stamp_ms, 3), Some(T))],
        T - 3_600_000,
    );
    assert!(slow.get_task("a").unwrap().is_some());
    assert_eq!(clock(&slow), stamp_ms * 10_000 + 3);

    let fast = VaporStore::open_in_memory("host-a").unwrap();
    let device = T + 3_600_000;
    let report = receive(
        &fast,
        &bound(None),
        &[
            received(change(1, "a", T + 60_000, 0), Some(T)),
            received(change(2, "b", T + SKEW_BOUND_MS + 1, 0), Some(T)),
        ],
        device,
    );
    // Held by the relay time although it is behind this device's clock.
    assert_eq!(report.held, 1);
    assert!(fast.get_task("b").unwrap().is_none());
    assert_eq!(clock(&fast), device * 10_000);

    let exact = VaporStore::open_in_memory("host-a").unwrap();
    let report = receive(
        &exact,
        &bound(Some(T)),
        &[
            received(change(1, "edge", T + SKEW_BOUND_MS, 9_999), Some(T)),
            received(change(2, "past", T + SKEW_BOUND_MS + 1, 0), Some(T)),
        ],
        T,
    );
    assert_eq!(report.held, 1);
    assert_eq!(clock(&exact), (T + SKEW_BOUND_MS) * 10_000);
}

#[test]
fn a_hello_without_clock_bound_releases_what_was_held_and_adopts_as_released() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let far = T + 3_600_000;
    receive(
        &store,
        &bound(None),
        &[received(change(1, "far", far, 0), Some(T))],
        T,
    );
    assert!(store.get_task("far").unwrap().is_none());
    let report = receive(&store, &hello(&[], None), &[], T + 1);
    assert_eq!(report.released, 1);
    assert!(store.get_task("far").unwrap().is_some());
    assert_eq!(clock(&store), far * 10_000);
    assert_eq!(receive(&store, &hello(&[], None), &[], T + 2).released, 0);
}

#[test]
fn clock_bound_never_adopts_a_stamp_at_the_packed_maximum() {
    for relay in [Some(T), Some(9_999_999_999_999)] {
        let store = VaporStore::open_in_memory("host-a").unwrap();
        let maximum = change(1, "max", 9_999_999_999_999, 9_999);
        receive(&store, &bound(relay), &[received(maximum, relay)], T);
        assert!(clock(&store) < 99_999_999_999_999_999);
        // Local writes go on.
        let stamp = store
            .upsert_task_fenced(&sample_task("local", "local", 1), 0, T + 1)
            .unwrap();
        assert!(stamp.0.as_str() < "99999999999999999");
    }
    // Without the feature the stamp is adopted, as the released build does, and the next
    // local write fails.
    let store = VaporStore::open_in_memory("host-a").unwrap();
    receive(
        &store,
        &hello(&[], None),
        &[received(
            change(1, "max", 9_999_999_999_999, 9_999),
            Some(T),
        )],
        T,
    );
    assert_eq!(
        store
            .upsert_task_fenced(&sample_task("local", "local", 1), 0, T + 1)
            .unwrap_err(),
        "HLC overflow"
    );
}

#[test]
fn holding_stops_at_the_cap_and_reports_full_without_dropping() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let limits = HoldLimits {
        rows: 2,
        bytes: 1 << 20,
    };
    let far = T + 3_600_000;
    let page: Vec<ReceivedChange> = (1..=4)
        .map(|seq| received(change(seq, &format!("f{seq}"), far, 0), Some(T)))
        .collect();
    let report = store
        .apply_received_with_limits(&bound(None), &page, now(T), limits)
        .unwrap();
    assert_eq!(report.held, 2);
    assert!(matches!(report.state, HoldState::Full { rows: 2, .. }));
    // The position stops before the change it could not hold, so it is pulled again.
    assert_eq!(store.sync_watermark_seq().unwrap(), 2);
    let report = store
        .apply_received_with_limits(&bound(Some(far)), &page[2..], now(T), limits)
        .unwrap();
    assert_eq!((report.released, report.held), (2, 0));
    assert_eq!(report.state, HoldState::Empty);
    for seq in 1..=4 {
        assert!(store.get_task(&format!("f{seq}")).unwrap().is_some());
    }
    // The byte cap stops the same way.
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let report = store
        .apply_received_with_limits(
            &bound(None),
            &page,
            now(T),
            HoldLimits {
                rows: 100,
                bytes: 10,
            },
        )
        .unwrap();
    assert_eq!(report.held, 0);
    assert!(matches!(
        report.state,
        HoldState::Full { rows: 0, bytes: 0 }
    ));
    assert_eq!(store.sync_watermark_seq().unwrap(), 0);
}

#[test]
fn a_corrupt_held_row_is_set_aside_and_reported() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    receive(
        &store,
        &bound(None),
        &[received(change(2, "far", T + 3_600_000, 0), Some(T))],
        T,
    );
    store
        .inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "INSERT INTO _vapor_sync_held(server_seq, relay_received_ms, change_json) VALUES(1, 0, 'not json')",
            &[],
        )
        .unwrap();
    let report = receive(&store, &bound(Some(T + 3_600_000)), &[], T);
    assert_eq!((report.set_aside, report.released), (1, 1));
    // Kept, marked, and still counted against the cap.
    assert!(matches!(report.state, HoldState::Holding { rows: 1, .. }));
    assert_eq!(receive(&store, &hello(&[], None), &[], T).set_aside, 0);
    let guard = store.inner.lock().unwrap();
    let rows = guard
        .conn
        .query("SELECT server_seq, set_aside FROM _vapor_sync_held", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].get_string(1).is_empty());
}

// A row stamp ahead only because one field is: the fields within the bound are applied now
// and the far field waits.
#[test]
fn a_mixed_core_task_holds_only_its_far_fields() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    receive(
        &store,
        &bound(None),
        &[received(change(1, "t", T - 10, 0), Some(T))],
        T,
    );
    let mut task = serde_json::to_value(sample_task("t", "t", 20)).unwrap();
    task["title"] = json!("near title");
    task["prompt"] = json!("far prompt");
    let mixed: SyncChange = serde_json::from_value(json!({
        "serverSeq": 2, "namespace": "core", "table": "core_tasks", "pk": "t", "op": "upsert",
        "hlc": stamp(T + 3_600_000, 0), "fence": 0, "changedCols": ["title", "prompt"],
        "colHlcs": {"title": stamp(T + 1, 0), "prompt": stamp(T + 3_600_000, 0)},
        "envelope": task,
    }))
    .unwrap();
    let report = receive(&store, &bound(None), &[received(mixed, Some(T))], T);
    assert_eq!(report.held, 1);
    let task = store.get_task("t").unwrap().unwrap();
    assert_eq!(task.title, "near title");
    assert_ne!(task.prompt, "far prompt");
    assert_eq!(clock(&store), (T + 1) * 10_000);

    let report = receive(&store, &bound(Some(T + 3_600_000)), &[], T);
    assert_eq!(report.released, 1);
    assert_eq!(store.get_task("t").unwrap().unwrap().prompt, "far prompt");
}
