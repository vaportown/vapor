// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Mailbox order, folding, and the bounds.

use serde_json::json;

use super::{NoScript, arrival, mid, name, run, step, world};
use crate::Config;
use crate::ids::MissionId;
use crate::mailbox::{
    Accepted, Arrival, ChildChange, Control, EntryState, Issuer, MAX_CONTROL, MAX_NORMAL,
    Occurrence,
};
use crate::tables::Status;

fn message(m: &MissionId, firing: String) -> Arrival {
    arrival(m, Occurrence::Message { firing })
}

#[test]
fn overflow_folds_and_counts_every_occurrence() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    for i in 0..(MAX_NORMAL + 10) {
        let r = t.accept(message(&m, format!("f{i}")), &config);
        assert!(
            !matches!(r, Accepted::Duplicate | Accepted::NoMission),
            "{r:?}"
        );
    }
    let pending: Vec<_> = t
        .mailbox
        .values()
        .filter(|e| e.mission == m && e.state == EntryState::Pending)
        .collect();
    assert_eq!(pending.len(), MAX_NORMAL + 1);
    let counted: u64 = pending.iter().map(|e| e.count).sum();
    assert_eq!(
        counted,
        (MAX_NORMAL + 10) as u64,
        "nothing is lost uncounted"
    );
    for folded in [MAX_NORMAL, MAX_NORMAL + 5] {
        assert_eq!(
            t.accept(message(&m, format!("f{folded}")), &config),
            Accepted::Duplicate,
            "a folded occurrence delivered again is still a repeat (the first fold too)"
        );
    }
}

#[test]
fn the_control_lane_is_bounded() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    let pause = |i: usize| Arrival {
        issuer: Issuer::person(),
        ..arrival(
            &m,
            Occurrence::Control {
                request: format!("p{i}"),
                command: Control::Paused,
            },
        )
    };
    for i in 0..MAX_CONTROL {
        assert!(matches!(t.accept(pause(i), &config), Accepted::New(_)));
    }
    assert_eq!(t.accept(pause(MAX_CONTROL), &config), Accepted::ControlFull);
}

#[test]
fn a_paused_mission_takes_only_its_control_lane() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    t.missions.get_mut(&m).unwrap().status = Status::Paused;
    t.accept(message(&m, "later".to_owned()), &config);
    assert!(t.next_entry(&m, &config).is_none());
    assert!(
        t.next_entry(&m, &Config::without(crate::Rule::ControlFirst))
            .is_none(),
        "pausing holds the normal lane even without control-first ordering"
    );
}

#[test]
fn state_events_coalesce_by_kind_and_subject() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    let update = |seq| Arrival {
        coalesce_state: true,
        ..Arrival {
            mission: m.clone(),
            issuer: Issuer::kernel(),
            occurrence: Occurrence::Log {
                seq,
                kind: "session.updated".to_owned(),
            },
            subject: "session/s1".to_owned(),
            body: json!({ "seq": seq }),
            at: seq,
            coalesce_state: false,
            hold: None,
        }
    };
    let first = t.accept(update(1), &config);
    let second = t.accept(update(2), &config);
    let Accepted::New(seq) = first else {
        panic!("{first:?}")
    };
    assert_eq!(second, Accepted::Coalesced(seq));
    let e = &t.mailbox[&seq];
    assert_eq!(
        (e.count, e.first_at, e.last_at, e.body.clone()),
        (2, 1, 2, json!({ "seq": 2 }))
    );
}

#[test]
fn held_entry_is_released_after_the_exit_that_releases_it() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    super::scenarios_launch(&mut t, &m, "fix", &config);
    let held = t.accept(
        Arrival {
            hold: Some(("rule/fix".to_owned(), name("fix"))),
            ..message(&m, "match-1".to_owned())
        },
        &config,
    );
    let folded = t.accept(
        Arrival {
            hold: Some(("rule/fix".to_owned(), name("fix"))),
            ..message(&m, "match-2".to_owned())
        },
        &config,
    );
    let Accepted::New(held) = held else {
        panic!("{held:?}")
    };
    assert_eq!(folded, Accepted::Coalesced(held));
    let generation = t.children[&(m.clone(), name("fix"))].generation;
    t.accept(
        Arrival {
            occurrence: Occurrence::Child {
                name: name("fix"),
                change: ChildChange::Exited { generation },
            },
            body: json!({ "reason": "finished" }),
            ..message(&m, String::new())
        },
        &config,
    );
    let exit_seq = t.next_seq - 1;
    step(&mut t, &m, &NoScript, &config);
    let e = &t.mailbox[&held];
    assert_eq!(e.state, EntryState::Pending);
    assert!(e.ready > exit_seq, "the mission sees the exit first");
    assert_eq!(e.count, 2);
}

#[test]
fn an_ended_mission_records_arrivals_as_dropped() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    t.accept(
        Arrival {
            occurrence: Occurrence::Control {
                request: "end".to_owned(),
                command: Control::Ending,
            },
            ..message(&m, String::new())
        },
        &config,
    );
    run(&mut t, &m, &NoScript, &config);
    assert_eq!(t.missions[&m].status, Status::Ended);
    let r = t.accept(message(&m, "late".to_owned()), &config);
    let Accepted::Dropped(seq) = r else {
        panic!("{r:?}")
    };
    assert_eq!(t.mailbox[&seq].reason.as_deref(), Some("ended"));
}
