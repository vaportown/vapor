// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use proptest::prelude::*;

fn page(positions: &[u64], gap: Option<Gap>, next: u64, head: u64) -> Page {
    Page {
        host: "desk".to_owned(),
        log: "first".to_owned(),
        events: positions
            .iter()
            .map(|&seq| Event {
                seq,
                id: seq.to_string(),
                source: DAEMON_SOURCE.to_owned(),
                event_type: EventType::parse("session.updated").unwrap(),
                time: Timestamp::from_millis(seq),
                received: Timestamp::from_millis(seq),
                host: "desk".to_owned(),
                subject: Subject::parse("session/test").unwrap(),
                refs: Refs::default(),
                cause: None,
                depth: 0,
                trust: Trust::Internal,
                verified: None,
                data: serde_json::json!({}),
            })
            .collect(),
        next,
        head,
        gap,
    }
}

#[test]
fn a_gap_never_wraps_or_overlaps_a_retained_event() {
    let limit = u64::MAX;
    let overflow = Gap { from: 0, to: 1 };
    assert!(
        page(&[], Some(overflow), limit, limit)
            .check(limit, 1)
            .is_err()
    );
    let gap = Some(Gap { from: 3, to: 6 });
    for invalid in [
        page(&[6], gap, 9, 9),
        page(&[9, 9], gap, 9, 9),
        page(&[], gap, 5, 9),
        page(&[], gap, 4, 4),
        page(&[7], gap, 6, 9),
        page(&[8, 7], gap, 8, 9),
    ] {
        assert!(invalid.check(2, 2).is_err(), "{invalid:?}");
    }
    assert!(page(&[], None, limit, 0).check(limit, 1).is_ok());
    assert!(page(&[7, 9], gap, 9, 10).check(2, 2).is_ok());
}

#[test]
fn a_received_page_makes_progress_without_skipping_visible_events() {
    for after in [0, 42, u64::MAX - 3] {
        let first = after + 1;
        let second = after + 2;
        let head = after + 3;
        assert!(page(&[first], None, head, head).check(after, 1).is_err());
        assert!(page(&[], None, after, head).check(after, 1).is_err());
        assert!(page(&[first], None, first, head).check(after, 1).is_ok());
        // A listener may remove the last event or even the entire page.
        assert!(page(&[first], None, second, head).check(after, 2).is_ok());
        assert!(page(&[], None, second, head).check(after, 2).is_ok());
        assert!(page(&[], None, head, head).check(head, 2).is_ok());
    }
}

#[test]
fn filtered_reads_skip_empty_regions_and_stop_at_a_full_page() {
    let gap = Some(Gap { from: 3, to: 6 });
    for (rows, expected) in [(&[][..], 12), (&[7][..], 12), (&[7, 9][..], 9)] {
        let source = page(rows, gap, 0, 12);
        let page = Page::for_reader(source.host, source.log, source.events, 12, gap, 2, 2).unwrap();
        assert_eq!(page.next, expected);
        assert!(page.check(2, 2).is_ok());
    }
    let source = page(&[10], gap, 0, 9);
    assert!(Page::for_reader(source.host, source.log, source.events, 9, gap, 2, 2).is_err());
}

#[cfg(feature = "blood")]
#[test]
fn release_and_source_cursors_agree_on_every_small_page() {
    let positions = [0, 1, 2, 3, 4, u64::MAX];
    for after in positions {
        for head in positions {
            for removed in positions {
                let gap = gap_after(after, removed);
                for rows in [
                    &[][..],
                    &[0][..],
                    &[1, 2][..],
                    &[3, 3][..],
                    &[4, 3][..],
                    &[u64::MAX][..],
                ] {
                    for claim in [None, Some(after), Some(4), Some(u64::MAX)] {
                        assert_eq!(
                            cursor(after, head, gap, 2, rows, claim),
                            reference_cursor(after, head, gap, 2, rows, claim),
                            "{after} {head} {gap:?} {rows:?} {claim:?}"
                        );
                    }
                }
            }
        }
    }
}

proptest! {
    #[test]
    fn retention_only_cuts_through_a_prefix(
        head: u64, aged: Option<u64>, previous: u64, capacity: u64, row: u64,
    ) {
        let retention = Retention { max_rows: capacity, max_age_ms: 0 };
        let through = retention.prune_through(aged, head, previous);
        prop_assert!(through <= head && through >= previous.min(head));
        prop_assert_eq!(through, reference_prefix(aged, head, previous, capacity));
        if row > 0 && row <= head {
            prop_assert_eq!(row <= through, row <= previous || row <= aged.unwrap_or(0) || head - row >= capacity);
        }
    }
}
