use super::*;
use crate::tests::sample_task;
use serde_json::json;

const T: u64 = 1_765_000_000_000;
const RELEASED_REPLAY: &str = include_str!("released-replay.txt");

fn hello(features: &[&str]) -> RelayHello {
    RelayHello {
        features: features.iter().map(|f| (*f).to_owned()).collect(),
    }
}

fn change(seq: i64, id: &str, ms: u64, counter: u16) -> SyncChange {
    let task = sample_task(id, id, 20);
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": id, "op": "upsert",
        "hlc": format!("{ms:013}{counter:04}-000000000000000b"), "fence": 0,
        "envelope": serde_json::to_value(task).unwrap(),
    }))
    .unwrap()
}

fn received(change: SyncChange, at: Option<u64>) -> ReceivedChange {
    ReceivedChange {
        change,
        relay_received_ms: at,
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

// The recorded sequence gives byte-for-byte the dump the released code gave, through the old
// entry point and through a hello that lacks the feature (with and without receive times).
#[test]
fn a_hello_without_clock_bound_merges_as_the_released_build() {
    assert_eq!(
        replay::replay(&|s, c, n| s.apply_remote_changes(c, n)),
        RELEASED_REPLAY
    );
    for features in [&[][..], &["stale_fence", "counter"][..]] {
        let hello = hello(features);
        let unflagged = replay::replay(&|s, c, n| {
            let pulled: Vec<ReceivedChange> =
                c.iter().map(|c| received(c.clone(), Some(T))).collect();
            s.apply_received_changes(&hello, &pulled, n)
                .map(|r| r.applied)
        });
        assert_eq!(unflagged, RELEASED_REPLAY);
    }
}

#[test]
fn clock_bound_holds_a_change_stamped_past_the_relay_receive_time() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let bound = hello(&[CLOCK_BOUND_FEATURE]);
    let far = T + SKEW_BOUND_MS + 1;
    let report = store
        .apply_received_changes(
            &bound,
            &[
                received(change(1, "near", T + SKEW_BOUND_MS, 0), Some(T)),
                received(change(2, "far", far, 0), Some(T)),
            ],
            T,
        )
        .unwrap();
    assert_eq!((report.held, report.released), (1, 0));
    assert_eq!(report.applied.head_watermark_seq, 2);
    assert!(store.get_task("near").unwrap().is_some());
    assert!(store.get_task("far").unwrap().is_none());
    // The near stamp, exactly at the bound, is adopted; the held one is not.
    assert_eq!(clock(&store), (T + SKEW_BOUND_MS) * 10_000);

    // A later page whose receive time brings the held stamp within the bound applies it.
    let report = store
        .apply_received_changes(
            &bound,
            &[received(change(3, "x", T + 2, 0), Some(T + 2))],
            T + 2,
        )
        .unwrap();
    assert_eq!((report.held, report.released), (0, 1));
    assert!(store.get_task("far").unwrap().is_some());
    assert_eq!(store.sync_watermark_seq().unwrap(), 3);
}

#[test]
fn a_hello_without_clock_bound_releases_what_was_held_and_adopts_as_released() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let far = T + 3_600_000;
    store
        .apply_received_changes(
            &hello(&[CLOCK_BOUND_FEATURE]),
            &[received(change(1, "far", far, 0), Some(T))],
            T,
        )
        .unwrap();
    assert!(store.get_task("far").unwrap().is_none());
    let report = store
        .apply_received_changes(&hello(&[]), &[], T + 1)
        .unwrap();
    assert_eq!(report.released, 1);
    assert!(store.get_task("far").unwrap().is_some());
    assert_eq!(clock(&store), far * 10_000);
    let report = store
        .apply_received_changes(&hello(&[]), &[], T + 2)
        .unwrap();
    assert_eq!(report.released, 0);
}

#[test]
fn clock_bound_never_adopts_a_stamp_at_the_packed_maximum() {
    for at in [None, Some(T)] {
        let store = VaporStore::open_in_memory("host-a").unwrap();
        let maximum = change(1, "max", 9_999_999_999_999, 9_999);
        store
            .apply_received_changes(&hello(&[CLOCK_BOUND_FEATURE]), &[received(maximum, at)], T)
            .unwrap();
        assert!(clock(&store) <= (T + SKEW_BOUND_MS) * 10_000);
        // Local writes go on.
        let stamp = store
            .upsert_task_fenced(&sample_task("local", "local", 1), 0, T + 1)
            .unwrap();
        assert!(stamp.0.as_str() < "9999999999999");
    }
    // Without the feature the stamp is adopted, as the released build does, and the next
    // local write fails.
    let store = VaporStore::open_in_memory("host-a").unwrap();
    store
        .apply_received_changes(
            &hello(&[]),
            &[received(
                change(1, "max", 9_999_999_999_999, 9_999),
                Some(T),
            )],
            T,
        )
        .unwrap();
    assert_eq!(
        store
            .upsert_task_fenced(&sample_task("local", "local", 1), 0, T + 1)
            .unwrap_err(),
        "HLC overflow"
    );
}

#[test]
fn clock_bound_caps_adoption_at_now_plus_the_bound_without_a_receive_time() {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    store
        .apply_received_changes(
            &hello(&[CLOCK_BOUND_FEATURE]),
            &[received(change(1, "ahead", T + 3_600_000, 0), None)],
            T,
        )
        .unwrap();
    // Without a receive time nothing is held, but the clock moves at most to now + 5 min.
    assert!(store.get_task("ahead").unwrap().is_some());
    assert_eq!(clock(&store), (T + SKEW_BOUND_MS) * 10_000);
}
