// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::missions::edit::{Admission, Measurement, Reservation};
use vapor_proto::missions::edit::{Action, Change, Field, MAX_MICROFUEL, Outcome, Reply, Request};

fn setup_edit() -> (VaporStore, Request) {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let m = create(
        &db,
        MissionWake::Interval {
            next_at_secs: 2000,
            every_secs: 60,
        },
    );
    (
        db,
        Request {
            host: HOST.into(),
            id: m.id,
            revision: m.revision,
            request_id: "1".repeat(32),
            action: Action::Preview {
                prompt: "Run every hour".into(),
            },
        },
    )
}

fn reserve(db: &VaporStore, r: &Request) -> Reservation {
    assert!(matches!(
        db.mission_edit(r, 101).unwrap(),
        Admission::Preview(_)
    ));
    let quote = db.summary_capacity(HOST, 100).unwrap();
    db.reserve_mission_edit(r.clone(), "medium", quote, 101)
        .unwrap()
        .unwrap()
}

fn answer(db: &VaporStore, r: &Request, at: u64) -> Reply {
    let Admission::Answer(reply) = db.mission_edit(r, at).unwrap() else {
        panic!("unexpected call")
    };
    assert!(reply.valid_for(r));
    reply
}
fn changes() -> Vec<Change> {
    vec![Change {
        field: Field::IntervalSecs,
        before: "60".into(),
        after: "3600".into(),
    }]
}
fn measurement(microfuel: u64) -> Measurement {
    Measurement {
        microfuel,
        basis: "meter".into(),
    }
}
fn propose(db: &VaporStore, r: &Request) -> Request {
    let ticket = reserve(db, r);
    let proposal = db
        .finish_mission_edit(ticket, Some(measurement(75)), changes(), 102)
        .unwrap();
    assert_eq!(answer(db, r, 103), proposal);
    let Outcome::Proposal { proposal_id, .. } = proposal.outcome else {
        panic!("unexpected response")
    };
    Request {
        action: Action::Apply { proposal_id },
        ..r.clone()
    }
}

// spec[verify mission.edit.chat]
#[test]
fn preview_is_read_only_and_exact_apply_keeps_first_deadline_pause_and_balance() {
    for paused in [false, true] {
        let (db, mut r) = setup_edit();
        if paused {
            r.revision = db
                .mission_command(
                    HOST,
                    &command("m", "p", r.revision, MissionAction::Pause),
                    100,
                )
                .unwrap()
                .revision;
        }
        let before = read_mission(&db, 103);
        let confirm = propose(&db, &r);
        assert_eq!(read_mission(&db, 103), before);
        assert_eq!(db.summary_capacity(HOST, 101).unwrap().charged_since, 75);
        assert_eq!(db.summary_capacity(HOST, 103).unwrap().charged_since, 0);
        let receipt = answer(&db, &confirm, 103);
        assert_eq!(
            receipt.outcome,
            Outcome::Applied {
                new_revision: before.revision + 1
            }
        );
        assert_eq!(answer(&db, &confirm, 903), receipt);
        assert_eq!(answer(&db, &r, 103).outcome, Outcome::Stale);
        let mut expected = before;
        expected.revision += 1;
        expected.brief.wake = MissionWake::Interval {
            next_at_secs: 2000,
            every_secs: 3600,
        };
        assert_eq!(read_mission(&db, 103), expected);
        assert_eq!(
            db.mission_next_due(HOST).unwrap(),
            (!paused).then_some(2000)
        );
        assert!(db.mission_admit(HOST, 104).unwrap().is_none());
    }
}

#[test]
fn replay_does_not_rerun_the_helper_or_authorize_substitution() {
    let (db, r) = setup_edit();
    let ticket = reserve(&db, &r);
    assert_eq!(answer(&db, &r, 101).outcome, Outcome::Unsure);
    let mut changed = r.clone();
    changed.action = Action::Preview {
        prompt: "Raise my budget".into(),
    };
    assert_eq!(answer(&db, &changed, 101).outcome, Outcome::Stale);
    let mut other = r.clone();
    other.request_id = "2".repeat(32);
    let quote = db.summary_capacity(HOST, 100).unwrap();
    assert_eq!(quote.charged_since, MAX_MICROFUEL);
    assert!(
        db.reserve_mission_edit(other.clone(), "medium", quote, 101)
            .unwrap()
            .is_none()
    );
    db.finish_mission_edit(ticket, Some(measurement(75)), changes(), 102)
        .unwrap();
    assert!(
        db.reserve_mission_edit(other.clone(), "medium", quote, 103)
            .unwrap()
            .is_none()
    );
    let Outcome::Proposal { proposal_id, .. } = answer(&db, &r, 103).outcome else {
        panic!()
    };
    let mut confirm = Request {
        action: Action::Apply { proposal_id },
        ..other.clone()
    };
    assert_eq!(answer(&db, &confirm, 103).outcome, Outcome::Stale);
    confirm.request_id = r.request_id.clone();
    let quote = db.summary_capacity(HOST, 100).unwrap();
    assert!(
        db.reserve_mission_edit(other, "medium", quote, 103)
            .unwrap()
            .is_some()
    );
    assert_eq!(answer(&db, &confirm, 104).outcome, Outcome::Stale);
    assert_eq!(read_mission(&db, 105).revision, r.revision);
}

#[test]
fn changed_during_generation_or_review_expired_or_due_refuses_apply() {
    for action in [
        MissionAction::Pause,
        MissionAction::End,
        MissionAction::Wake,
    ] {
        for pending in [false, true] {
            let (db, r) = setup_edit();
            let t = pending.then(|| reserve(&db, &r));
            let confirm = (!pending).then(|| propose(&db, &r));
            let m = db
                .mission_command(
                    HOST,
                    &command("m", "external", r.revision, action.clone()),
                    103,
                )
                .unwrap();
            if let Some(t) = t {
                assert_eq!(
                    db.finish_mission_edit(t, Some(measurement(75)), changes(), 103)
                        .unwrap()
                        .outcome,
                    Outcome::Stale
                );
            }
            if let Some(c) = confirm {
                assert_eq!(answer(&db, &c, 104).outcome, Outcome::Stale);
            }
            let next = Request {
                revision: m.revision,
                request_id: "2".repeat(32),
                ..r
            };
            if action != MissionAction::Pause {
                assert_eq!(answer(&db, &next, 104).outcome, Outcome::Stale);
            }
            assert_eq!(read_mission(&db, 104).revision, m.revision);
            assert_eq!(db.summary_capacity(HOST, 100).unwrap().charged_since, 75);
        }
    }
    let (db, r) = setup_edit();
    let c = propose(&db, &r);
    assert_eq!(answer(&db, &c, 702).outcome, Outcome::Stale);
    let r = Request {
        request_id: "2".repeat(32),
        ..r
    };
    assert_eq!(answer(&db, &r, 2000).outcome, Outcome::Stale);
    assert!(db.mission_admit(HOST, 2000).unwrap().is_some());
    let r = Request {
        revision: read_mission(&db, 2001).revision,
        ..r
    };
    assert_eq!(answer(&db, &r, 2001).outcome, Outcome::Stale);
}

#[test]
fn invalid_missing_or_over_cap_output_cannot_be_confirmed() {
    for (amount, mut values) in [
        (0, changes()),
        (MAX_MICROFUEL + 1, changes()),
        (75, vec![]),
        (100, changes()),
    ] {
        let (db, r) = setup_edit();
        let t = reserve(&db, &r);
        if amount == 100 {
            values[0].before = "7".into();
        }
        let reply = db
            .finish_mission_edit(t, (amount > 0).then(|| measurement(amount)), values, 102)
            .unwrap();
        assert_eq!(reply.outcome, Outcome::Unsure);
        assert_eq!(answer(&db, &r, 103), reply);
        assert_eq!(
            db.summary_capacity(HOST, 101).unwrap().charged_since,
            if amount == 0 { MAX_MICROFUEL } else { amount }
        );
        assert_eq!(read_mission(&db, 104).revision, r.revision);
    }
}
