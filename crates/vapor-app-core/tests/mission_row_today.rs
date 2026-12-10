// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session-shaped row shows what today's session list shows for the same record: the
//! row function in `vapor-core` against `SessionBucket::classify`, for every pair of
//! task state and attention kind, with and without a pull request landing.

use serde_json::json;
use vapor_app_core::presenter::SessionBucket;
use vapor_core::mission_row::{
    ChildActivity, ChildInput, Clock, Lifecycle, MissionRowInput, Outcome, PauseReason, RowState,
    row,
};
use vapor_proto::{AttentionKind, LandingPhase, TaskRecord, TaskState};

const STATES: [TaskState; 6] = [
    TaskState::Launching,
    TaskState::Working,
    TaskState::Waiting,
    TaskState::Idle,
    TaskState::Exited,
    TaskState::Failed,
];

const KINDS: [Option<AttentionKind>; 6] = [
    None,
    Some(AttentionKind::Permission),
    Some(AttentionKind::Question),
    Some(AttentionKind::Auth),
    Some(AttentionKind::Limit),
    Some(AttentionKind::Error),
];

const LANDINGS: [Option<LandingPhase>; 7] = [
    None,
    Some(LandingPhase::Checking),
    Some(LandingPhase::Failed),
    Some(LandingPhase::Merging),
    Some(LandingPhase::Merged),
    Some(LandingPhase::Advisory),
    Some(LandingPhase::Abandoned),
];

/// Fails to compile when a task state, attention kind, or landing phase is added, until
/// the lists above (and so the table) include it.
#[allow(dead_code)]
fn every_variant_is_listed(state: TaskState, kind: AttentionKind, phase: LandingPhase) {
    match state {
        TaskState::Launching
        | TaskState::Working
        | TaskState::Waiting
        | TaskState::Idle
        | TaskState::Exited
        | TaskState::Failed => {}
    }
    match kind {
        AttentionKind::Permission
        | AttentionKind::Question
        | AttentionKind::Auth
        | AttentionKind::Limit
        | AttentionKind::Error => {}
    }
    match phase {
        LandingPhase::Checking
        | LandingPhase::Failed
        | LandingPhase::Merging
        | LandingPhase::Merged
        | LandingPhase::Advisory
        | LandingPhase::Abandoned => {}
    }
}

fn task(
    state: TaskState,
    kind: Option<AttentionKind>,
    landing: Option<LandingPhase>,
) -> TaskRecord {
    let mut value = json!({
        "id": "task-1", "prompt": "p", "title": "Fix the release asset hash",
        "provider": "codex", "cwd": "/w", "project": "w", "rex_session": "s",
        "rex_window": null, "rex_block": null, "account_id": null, "session_id": null,
        "pid": null, "state": state, "headline": "h",
        "created_at_secs": 1, "updated_at_secs": 1,
    });
    if let Some(kind) = kind {
        value["attention"] =
            json!({"kind": kind, "message": "approve cargo test", "since_secs": 1});
    }
    if let Some(phase) = landing {
        value["facets"] = json!({
            vapor_proto::LANDING_FACET: {
                "repo": "o/n", "pr": 7, "url": "u", "phase": phase,
                "checks_passed": 0, "checks_total": 1,
            }
        });
    }
    serde_json::from_value(value).expect("a task record")
}

fn session_row(task: &TaskRecord) -> MissionRowInput {
    MissionRowInput {
        status: Lifecycle::Active,
        pause_reason: PauseReason::Person,
        kept: false,
        group: false,
        title: task.title.clone(),
        name: None,
        children_ever: 1,
        child_missions: Vec::new(),
        children: vec![ChildInput {
            session: task.id.clone(),
            activity: ChildActivity::from_task(task),
            queued: false,
            retired: false,
        }],
        deciding: false,
        decisions: Vec::new(),
        starts_waiting: 0,
        next_due: None,
        last_work_secs: None,
        max_parallel: None,
        outcome: Outcome::from_task(task),
    }
}

#[test]
fn every_task_state_and_attention_shows_as_today() {
    let clock = Clock {
        now_secs: 1_796_824_800,
        utc_offset_secs: 0,
    };
    let mut cells = 0;
    for state in STATES {
        for kind in KINDS {
            for landing in LANDINGS {
                let task = task(state, kind, landing);
                let today = SessionBucket::classify(&task);
                let shown = row(&session_row(&task), clock);
                let expected = match today {
                    SessionBucket::NeedsYou => RowState::NeedsYou,
                    SessionBucket::Working => RowState::Working,
                    SessionBucket::Ready => RowState::Ready,
                    SessionBucket::Recent => RowState::Ended,
                };
                assert_eq!(shown.state, expected, "{state:?} {kind:?} {landing:?}");
                assert_eq!(
                    shown.waiting_on_you > 0,
                    today == SessionBucket::NeedsYou,
                    "{state:?} {kind:?} {landing:?}"
                );
                // Exited and failed stay distinct through the outcome.
                match state {
                    TaskState::Exited => assert_eq!(shown.sentence, "Finished"),
                    TaskState::Failed => assert_eq!(shown.sentence, "Failed"),
                    _ => {}
                }
                cells += 1;
            }
        }
    }
    assert_eq!(cells, 6 * 6 * 7);
}
