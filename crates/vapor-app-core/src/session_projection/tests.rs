// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::{SessionBrowser, bindings::SurfaceCore, tests::mk_task};
use vapor_proto::{AttentionKind, HostId, PoolEvent, TaskAttention, TaskState};

fn input(task: &TaskRecord) -> SurfaceSessionInput {
    SurfaceSessionInput {
        key: task.into(),
        record_json: Some(serde_json::to_string(task).unwrap()),
    }
}

fn reuse(task: &TaskRecord) -> SurfaceSessionInput {
    SurfaceSessionInput {
        key: task.into(),
        record_json: None,
    }
}

// spec[verify ui.app.shared-contracts]
// spec[verify ui.chip.project-label]
fn compare(list: &SurfaceSessionList, tasks: &[TaskRecord], query: &str, width: f32) {
    let mut browser = SessionBrowser::new();
    browser.set_query(query);
    let full = browser.present(tasks, ViewportClass::from_width_pt(width));
    assert_eq!(list.rows.len(), full.total_matching);
    for (row, expected) in list
        .rows
        .iter()
        .zip(full.sections.iter().flat_map(|s| &s.rows))
    {
        assert_eq!(row.key, SurfaceSessionKey::from(&expected.task));
        assert_eq!(row.bucket, expected.bucket);
        assert_eq!(row.project_label, expected.project_label);
    }
}

#[test]
fn projected_changes_match_the_full_presenter_and_keep_host_identity() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let mut a = mk_task("same", "alpha", TaskState::Working, 10);
    a.host_id = Some(HostId("café".into()));
    a.project = "project-with-a-long-identifier".into();
    let mut b = a.clone();
    b.host_id = Some(HostId("cafe\u{301}".into()));
    b.title = "beta".into();
    let c = mk_task("done", "finished", TaskState::Exited, 3);
    let mut tasks = [a, b, c];
    let first = core
        .project_sessions(None, tasks.iter().map(input).collect(), "".into(), 900.0)
        .unwrap();
    compare(&first, &tasks, "", 900.0);
    assert!(
        first
            .rows
            .iter()
            .all(|r| r.changed && r.previous_position.is_none())
    );
    tasks[1].attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "Choose a color".into(),
        since_secs: 12,
    });
    tasks[1].updated_at_secs = 12;
    let delta = core
        .project_sessions(
            Some(first.revision),
            vec![reuse(&tasks[0]), input(&tasks[1]), reuse(&tasks[2])],
            "".into(),
            900.0,
        )
        .unwrap();
    compare(&delta, &tasks, "", 900.0);
    assert_eq!(delta.rows[0].previous_position, Some(1));
    assert!(delta.rows[0].changed);
    assert_eq!(delta.rows[1].previous_position, Some(0));
    assert!(!delta.rows[1].changed);
    assert!(!delta.rows[2].changed);
    let filtered = core
        .project_sessions(
            Some(delta.revision),
            tasks.iter().map(reuse).collect(),
            "color beta".into(),
            360.0,
        )
        .unwrap();
    compare(&filtered, &tasks, "color beta", 360.0);
    assert_eq!(filtered.rows.len(), 1);
    assert!(filtered.rows[0].changed, "compact label changed");
    assert_eq!(filtered.removed_positions, [1, 2]);
    let end = core
        .project_sessions(
            Some(filtered.revision),
            vec![reuse(&tasks[0])],
            "".into(),
            360.0,
        )
        .unwrap();
    compare(&end, &tasks[..1], "", 360.0);
    assert_eq!(end.removed_positions, [0]);
    assert!(end.rows[0].changed && end.rows[0].previous_position.is_none());
}

#[test]
fn a_query_can_reuse_the_whole_list_only_at_the_current_revision() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    assert!(core.filter_sessions(0, "".into(), 800.0).is_err());
    let tasks = [
        mk_task("a", "one", TaskState::Working, 10),
        mk_task("b", "two", TaskState::Idle, 9),
    ];
    let all = core
        .project_sessions(None, tasks.iter().map(input).collect(), "".into(), 800.0)
        .unwrap();
    let narrow = core
        .filter_sessions(all.revision, "two".into(), 360.0)
        .unwrap();
    compare(&narrow, &tasks, "two", 360.0);
    assert_eq!(narrow.rows[0].previous_position, Some(1));
    assert_eq!(narrow.removed_positions, [0]);
    assert!(
        core.filter_sessions(all.revision, "one".into(), 800.0)
            .is_err()
    );
    let restored = core
        .filter_sessions(narrow.revision, "".into(), 800.0)
        .unwrap();
    compare(&restored, &tasks, "", 800.0);
    assert!(restored.rows[0].changed && restored.rows[0].previous_position.is_none());
    assert_eq!(restored.rows[1].previous_position, Some(0));
    let after = core
        .project_sessions(
            Some(restored.revision),
            vec![reuse(&tasks[0])],
            "".into(),
            800.0,
        )
        .unwrap();
    assert_eq!(after.removed_positions, [1]);
}

#[test]
fn invalid_deltas_do_not_apply_a_prefix_or_advance_the_revision() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let a = mk_task("one", "latest", TaskState::Working, 42);
    let b = mk_task("two", "other", TaskState::Working, 43);
    let mut older = a.clone();
    older.updated_at_secs = 41;
    let mut wrong = input(&a);
    wrong.key.host_id = Some("other".into());
    let mut malformed = input(&b);
    malformed.record_json = Some("{".into());
    let mut replacement = a.clone();
    replacement.title = "must not leak".into();
    let first = core
        .project_sessions(None, vec![input(&a)], "latest".into(), 720.0)
        .unwrap();
    let before = core.sessions(720.0).unwrap();
    for (base, rows) in [
        (None, vec![reuse(&a)]),
        (Some(first.revision + 1), vec![input(&b)]),
        (Some(first.revision), vec![input(&older)]),
        (Some(first.revision), vec![reuse(&b)]),
        (Some(first.revision), vec![reuse(&a), input(&a)]),
        (Some(first.revision), vec![wrong]),
        (Some(first.revision), vec![input(&replacement), malformed]),
        (Some(first.revision), vec![reuse(&a); MAX_ROWS + 1]),
    ] {
        assert!(
            core.project_sessions(base, rows, "other".into(), 720.0)
                .is_err()
        );
        assert_eq!(core.sessions(720.0).unwrap(), before);
    }
    let next = core
        .project_sessions(Some(first.revision), vec![reuse(&a)], "".into(), 720.0)
        .unwrap();
    assert_eq!(next.revision, first.revision + 1);
    assert!(!next.rows[0].changed);
    assert!(
        core.project_sessions(Some(first.revision), vec![input(&b)], "".into(), 720.0)
            .is_err()
    );
}

#[test]
fn snapshot_after_a_gap_and_legacy_writes_cannot_retain_old_records() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let a = mk_task("one", "before", TaskState::Working, 42);
    let b = mk_task("one", "after", TaskState::Idle, 3);
    let first = core
        .project_sessions(None, vec![input(&a)], "".into(), 720.0)
        .unwrap();
    core.update_tasks("[]".into()).unwrap();
    assert!(
        core.project_sessions(Some(first.revision), vec![reuse(&a)], "".into(), 720.0)
            .is_err()
    );
    let next = core
        .project_sessions(None, vec![input(&b)], "".into(), 720.0)
        .unwrap();
    assert_ne!(first.revision, next.revision);
    assert!(next.rows[0].previous_position.is_none());
    assert_eq!(next.rows[0].bucket, SessionBucket::Ready);
    core.apply_event(serde_json::to_string(&PoolEvent::TaskUpdated(a.clone())).unwrap())
        .unwrap();
    assert!(
        core.project_sessions(Some(next.revision), vec![reuse(&b)], "".into(), 720.0)
            .is_err()
    );
    let last = core
        .project_sessions(None, vec![input(&a)], "".into(), 720.0)
        .unwrap();
    let empty = core
        .project_sessions(Some(last.revision), vec![], "".into(), 720.0)
        .unwrap();
    assert_eq!(empty.removed_positions, [0]);
    assert!(empty.rows.is_empty());
    assert!(!core.sessions(720.0).unwrap().contains("before"));
}

#[test]
fn an_eviction_at_capacity_retains_only_the_list_the_client_sent() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let tasks: Vec<_> = (0..=MAX_ROWS)
        .map(|i| mk_task(&i.to_string(), "work", TaskState::Working, i as u64))
        .collect();
    let first = core
        .project_sessions(
            None,
            tasks[..MAX_ROWS].iter().map(input).collect(),
            "".into(),
            720.0,
        )
        .unwrap();
    let rows = tasks[1..MAX_ROWS]
        .iter()
        .map(reuse)
        .chain([input(&tasks[MAX_ROWS])])
        .collect();
    let next = core
        .project_sessions(Some(first.revision), rows, "".into(), 720.0)
        .unwrap();
    compare(&next, &tasks[1..], "", 720.0);
    assert_eq!(next.rows.iter().filter(|row| row.changed).count(), 1);
    assert_eq!(next.removed_positions, [MAX_ROWS as u32 - 1]);
}

#[test]
fn two_writers_cannot_publish_from_the_same_base() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let a = mk_task("a", "start", TaskState::Working, 10);
    let first = core
        .project_sessions(None, vec![input(&a)], "".into(), 720.0)
        .unwrap();
    let write = |state| {
        let row = mk_task("a", "edit", state, 11);
        core.project_sessions(Some(first.revision), vec![input(&row)], "".into(), 720.0)
    };
    let (one, two) = std::thread::scope(|s| {
        let one = s.spawn(|| write(TaskState::Exited));
        let two = write(TaskState::Idle);
        (one.join().unwrap(), two)
    });
    assert_ne!(one.is_ok(), two.is_ok());
    let winner = one.or(two).unwrap();
    let after = core
        .project_sessions(Some(winner.revision), vec![reuse(&a)], "".into(), 720.0)
        .unwrap();
    assert_eq!(winner.rows[0].bucket, after.rows[0].bucket);
    assert!(!after.rows[0].changed);
}

#[test]
fn bounds_apply_to_retained_records_too() {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let mut a = mk_task("a", "large", TaskState::Idle, 10);
    a.prompt = "x".repeat(MAX_BYTES / 2);
    let mut b = a.clone();
    b.id = "b".into();
    let start = core
        .project_sessions(None, vec![input(&a)], "".into(), 720.0)
        .unwrap();
    let base = Some(start.revision);
    assert!(
        core.project_sessions(base, vec![reuse(&a), input(&b)], "".into(), 720.0)
            .is_err()
    );
    assert!(
        core.project_sessions(base, vec![reuse(&a)], "x".repeat(MAX_QUERY + 1), 720.0)
            .is_err()
    );
    assert!(
        core.project_sessions(base, vec![reuse(&a)], "".into(), f32::NAN)
            .is_err()
    );
    assert!(
        core.project_sessions(base, vec![reuse(&a)], "".into(), 720.0)
            .is_ok()
    );
}

fn check_replay(operations: Vec<(u8, u8, u8)>) {
    let core = SurfaceCore::open("client".into(), None).unwrap();
    let mut tasks: Vec<TaskRecord> = vec![];
    let mut previous: Option<SurfaceSessionList> = None;
    for (step, (slot, op, filter)) in operations.into_iter().enumerate() {
        let mut edited = None;
        match op {
            0 if !tasks.is_empty() => {
                tasks.remove(slot as usize % tasks.len());
            }
            1 => tasks.reverse(),
            _ => {
                let state =
                    [TaskState::Working, TaskState::Idle, TaskState::Exited][op as usize % 3];
                let mut task = mk_task(
                    &(slot / 2).to_string(),
                    if slot % 2 == 0 { "red" } else { "blue" },
                    state,
                    step as u64 / 2,
                );
                task.host_id = Some(HostId(format!("host-{}", slot % 2)));
                let key = SurfaceSessionKey::from(&task);
                tasks.retain(|row| SurfaceSessionKey::from(row) != key);
                tasks.push(task);
                edited = Some(key);
            }
        }
        let query = ["", "red", "blue"][filter as usize];
        let width = if step % 2 == 0 { 360.0 } else { 800.0 };
        let rows = tasks
            .iter()
            .map(|t| {
                if Some(SurfaceSessionKey::from(t)) == edited {
                    input(t)
                } else {
                    reuse(t)
                }
            })
            .collect();
        let view = core
            .project_sessions(
                previous.as_ref().map(|v| v.revision),
                rows,
                query.into(),
                width,
            )
            .unwrap();
        compare(&view, &tasks, query, width);
        if let Some(before) = previous {
            for row in &view.rows {
                let pos = before.rows.iter().position(|old| old.key == row.key);
                assert_eq!(row.previous_position, pos.map(|i| i as u32));
                assert_eq!(
                    row.changed,
                    Some(&row.key) == edited.as_ref() || pos.is_none()
                );
            }
            let removed: Vec<_> = before
                .rows
                .into_iter()
                .enumerate()
                .filter(|(_, old)| !view.rows.iter().any(|r| r.key == old.key))
                .map(|(i, _)| i as u32)
                .collect();
            assert_eq!(removed, view.removed_positions);
        }
        previous = Some(view);
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(12))]
    #[test]
    fn replay_matches_a_fresh_presentation(
        operations in proptest::collection::vec((0u8..8, 0u8..6, 0u8..3), 1..32)
    ) {
        check_replay(operations);
    }
}
