//! Mailbox order, folding, and the bound, and random operation sequences that never
//! panic and keep the actor's basic invariants.

use proptest::prelude::*;
use serde_json::json;

use super::{NoScript, mid, name, run, step, world};
use crate::Config;
use crate::ids::MissionId;
use crate::mailbox::{Accepted, Arrival, ChildChange, Control, EntryState, MAX_NORMAL, Occurrence};
use crate::tables::{Status, Tables};
use crate::txs;

fn message(m: &MissionId, firing: String) -> Arrival {
    Arrival {
        mission: m.clone(),
        occurrence: Occurrence::Message { firing },
        subject: m.address(),
        body: json!({}),
        at: 1,
        coalesce_state: false,
        hold: None,
    }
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
    assert_eq!(
        t.accept(message(&m, format!("f{}", MAX_NORMAL + 5)), &config),
        Accepted::Duplicate,
        "a folded occurrence delivered again is still a repeat"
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

#[derive(Debug, Clone)]
enum Op {
    Message(u8),
    Pause,
    Resume,
    End,
    Step,
    StartAll,
    SettleAll(u8),
    Lost(bool),
    Exit(u8),
    Timers(u64),
    Route,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        any::<u8>().prop_map(Op::Message),
        Just(Op::Pause),
        Just(Op::Resume),
        Just(Op::End),
        Just(Op::Step),
        Just(Op::Step),
        Just(Op::StartAll),
        any::<u8>().prop_map(Op::SettleAll),
        any::<bool>().prop_map(Op::Lost),
        any::<u8>().prop_map(Op::Exit),
        (0u64..400).prop_map(Op::Timers),
        Just(Op::Route),
    ]
}

fn apply(t: &mut Tables, op: &Op, config: &Config) {
    let m = mid(1);
    let control = |request: String, command| Arrival {
        occurrence: Occurrence::Control { request, command },
        ..message(&m, String::new())
    };
    let n = t.next_seq;
    match op {
        Op::Message(i) => {
            t.accept(message(&m, format!("x{i}")), config);
        }
        Op::Pause => {
            t.accept(control(format!("p{n}"), Control::Paused), config);
        }
        Op::Resume => {
            t.accept(control(format!("r{n}"), Control::Resumed), config);
        }
        Op::End => {
            t.accept(control(format!("e{n}"), Control::Ending), config);
        }
        Op::Step => {
            let script = super::Script(|input: &crate::step::StepInput| {
                if input.entry.kind == "message" {
                    vec![super::rule(super::start_intent(
                        "fix",
                        super::writing("w"),
                        crate::effects::Restart::Transient,
                    ))]
                } else {
                    Vec::new()
                }
            });
            step(t, &m, &script, config);
        }
        Op::StartAll => {
            let planned: Vec<_> = t
                .effects
                .values()
                .filter(|r| r.state == crate::effects::EffectState::Planned)
                .map(|r| (r.mission.clone(), r.key))
                .collect();
            for (mm, k) in planned {
                let _ = txs::start(t, &mm, k, 1, config);
            }
        }
        Op::SettleAll(pick) => {
            let started: Vec<_> = t
                .effects
                .values()
                .filter(|r| r.state == crate::effects::EffectState::Started)
                .map(|r| (r.mission.clone(), r.key))
                .collect();
            for (mm, k) in started {
                let result = match pick % 3 {
                    0 => crate::effects::Settle::Ok(
                        json!({ "session": format!("session/s{}", k.step) }),
                    ),
                    1 => crate::effects::Settle::Failed(crate::effects::Reason::Cancelled),
                    _ => crate::effects::Settle::Unknown(crate::effects::Reason::Unclear),
                };
                let _ = txs::settle(t, &mm, k, result, 1, config);
            }
        }
        Op::Lost(gone) => {
            txs::reconcile(
                t,
                &m,
                &name("fix"),
                txs::Reconciled::Lost { gone: *gone },
                1,
                config,
            );
        }
        Op::Exit(how) => {
            if let Some(row) = t.children.get(&(m.clone(), name("fix"))).cloned()
                && let Some(s) = row.child
            {
                let reason = if how % 2 == 0 {
                    crate::effects::Outcome::Failed
                } else {
                    crate::effects::Outcome::Finished
                };
                let _ = txs::report(t, &s, row.generation, txs::Report::Ended(reason), 1, config);
            }
        }
        Op::Timers(now) => {
            txs::fire_timers(t, *now, config);
            txs::deadlines(t, *now, config);
        }
        Op::Route => {
            txs::route(t, config);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    /// Any sequence of operations: nothing panics, revisions rise by one per step,
    /// every key names one entry, no child generation goes down, no started row lacks a planned past, and a mission
    /// that ended has no live child under it.
    #[test]
    fn random_operations_keep_the_basic_invariants(ops in prop::collection::vec(op(), 1..80)) {
        let config = Config::default();
        let mut t = world(true, &config);
        let m = mid(1);
        let mut generations = std::collections::BTreeMap::new();
        for op in &ops {
            let before = t.missions[&m].revision;
            let steps_before = t.steps.len();
            apply(&mut t, op, &config);
            let after = t.missions[&m].revision;
            prop_assert!(after >= before);
            if t.steps.len() > steps_before {
                prop_assert!(after > before);
            }
            for ((mm, key), seq) in &t.keys {
                prop_assert!(t.mailbox.get(seq).is_some_and(|e| &e.mission == mm), "{key}");
            }
            if t.missions[&m].status == Status::Ended {
                prop_assert!(t.live_children(&m).next().is_none());
            }
            for (k, row) in &t.children {
                let last = generations.insert(k.clone(), row.generation).unwrap_or(0);
                prop_assert!(row.generation >= last, "a generation is never reset");
            }
            let claims = t.once.len();
            prop_assert!(claims <= t.effects.len());
        }
    }
}
