// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A move carries the child's waiting entries: what the old mission had not acted
//! on is acted on by the mission that now holds the child, and no move waits for
//! the child to fall quiet.

use super::scenarios::{end_by_person, launch, planned_starts};
use super::{Check, NOW, NoScript, ensure, mid, name, run, world, writing};
use crate::Config;
use crate::effects::{Outcome, Restart};
use crate::ids::{ChildRef, MissionId};
use crate::mailbox::{ChildChange, EntryState, Occurrence};
use crate::tables::{Status, Tables};
use crate::txs::{self, MoveRefused, Report};

type Scenario = fn(&Config) -> Check;

macro_rules! scenarios {
    ($($name:ident),* $(,)?) => {
        pub(crate) const ALL: &[(&str, Scenario)] = &[$((stringify!($name), $name as Scenario)),*];
        mod named {
            $(
                #[test]
                fn $name() {
                    super::$name(&crate::Config::default()).unwrap();
                }
            )*
        }
    };
}

scenarios!(
    routed_exit_moves_with_the_child,
    chatty_child_moves_at_once,
    carried_entries_keep_log_order,
    move_out_of_an_ending_mission_carries_its_entries,
    move_into_an_ending_mission_is_refused,
);

/// Entries in `m` about child `child` that are still waiting.
fn waiting_about(t: &Tables, m: &MissionId, child: &str) -> Vec<u64> {
    t.mailbox
        .values()
        .filter(|e| {
            &e.mission == m
                && matches!(e.state, EntryState::Pending | EntryState::Held)
                && matches!(&e.occurrence, Occurrence::Child { name: n, .. } if *n == name(child))
        })
        .map(|e| e.seq)
        .collect()
}

/// Moves the child and checks that nothing about it still waits in the old mission.
/// Returns the move's log sequence and the first mailbox sequence after it.
fn move_now(
    t: &mut Tables,
    s: &ChildRef,
    a: &MissionId,
    b: &MissionId,
    config: &Config,
) -> Result<(u64, u64), String> {
    let moved = txs::move_child(t, s, a, b, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        waiting_about(t, a, "fix").is_empty(),
        "nothing about the child waits in the old mission after the move",
    )?;
    Ok((moved, t.next_seq))
}

/// After the move, the old mission's only entry about the child is `child.left`.
fn only_left_reaches(t: &Tables, a: &MissionId, s: &ChildRef, (moved, after): (u64, u64)) -> Check {
    let since: Vec<&Occurrence> = t
        .mailbox
        .values()
        .filter(|e| &e.mission == a && e.seq >= after)
        .filter(|e| {
            e.subject == s.to_string()
                || matches!(&e.occurrence, Occurrence::Child { name: n, .. } if *n == name("fix"))
        })
        .map(|e| &e.occurrence)
        .collect();
    ensure(
        since
            == [&Occurrence::Moved {
                seq: moved,
                joined: false,
            }],
        "the old mission gets child.left, from the router, and nothing else",
    )
}

// An exit already routed but not yet stepped moves with the child: the target, which
// is kept, restarts the failed child, and the old mission never steps the exit.
fn routed_exit_moves_with_the_child(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Transient, config)?;
    txs::report(&mut t, &s, 1, Report::Ended(Outcome::Failed), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    while txs::route(&mut t, config) > 0 {}
    ensure(
        waiting_about(&t, &a, "fix").len() == 1,
        "the exit waits in the old mission",
    )?;
    let moved = move_now(&mut t, &s, &a, &b, config)?;
    ensure(
        waiting_about(&t, &b, "fix").len() == 1,
        "the exit waits in the target",
    )?;
    while txs::route(&mut t, config) > 0 {}
    run(&mut t, &a, &NoScript, config);
    run(&mut t, &b, &NoScript, config);
    ensure(
        planned_starts(&t, &b) == 1 && planned_starts(&t, &a) == 0,
        "the target restarts the failed child; the old mission does not",
    )?;
    only_left_reaches(&t, &a, &s, moved)
}

// A child that keeps reporting moves at once: what the router has passed moves as
// entries, and what it has not reaches the target.
fn chatty_child_moves_at_once(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let mut reports = Vec::new();
    for i in 0..6 {
        let q = txs::report(&mut t, &s, 1, Report::NeedsYou(i % 2 == 0), NOW, config)
            .map_err(|e| format!("{e:?}"))?;
        reports.push(q);
        if i == 2 {
            txs::route(&mut t, config);
        }
    }
    let moved = move_now(&mut t, &s, &a, &b, config)?;
    while txs::route(&mut t, config) > 0 {}
    run(&mut t, &a, &NoScript, config);
    run(&mut t, &b, &NoScript, config);
    for q in reports {
        ensure(
            t.mailbox
                .values()
                .any(|e| e.mission == b && e.log_seq == Some(q) && e.state == EntryState::Done),
            "every report before the move is stepped by the target",
        )?;
    }
    only_left_reaches(&t, &a, &s, moved)
}

// Carried entries keep their keys and log sequences, and the target consumes them in
// log order even when the old mailbox had them in another order.
fn carried_entries_keep_log_order(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let q1 = txs::report(&mut t, &s, 1, Report::NeedsYou(true), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    let q2 = txs::report(&mut t, &s, 1, Report::NeedsYou(false), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    while txs::route(&mut t, config) > 0 {}
    let seqs = waiting_about(&t, &a, "fix");
    let [first, second] = seqs[..] else {
        return Err("two entries wait in the old mission".to_owned());
    };
    // A held entry released after its neighbour gets the later slot.
    let late = t.next_seq;
    t.next_seq += 1;
    if let Some(e) = t.mailbox.get_mut(&first) {
        e.ready = late;
    }
    let keys: Vec<String> = [first, second]
        .iter()
        .filter_map(|q| t.mailbox.get(q).map(|e| e.key.clone()))
        .collect();
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    let order: Vec<(Option<u64>, String)> = {
        let mut carried: Vec<_> = t
            .mailbox
            .values()
            .filter(|e| e.mission == b && matches!(e.occurrence, Occurrence::Child { .. }))
            .filter(|e| e.state == EntryState::Pending)
            .collect();
        carried.sort_by_key(|e| e.ready);
        carried
            .into_iter()
            .map(|e| (e.log_seq, e.key.clone()))
            .collect()
    };
    ensure(
        order == [(Some(q1), keys[0].clone()), (Some(q2), keys[1].clone())],
        "the target holds both, with their keys, in log order",
    )?;
    ensure(
        keys.iter()
            .all(|k| t.keys.contains_key(&(b.clone(), k.clone())))
            && keys
                .iter()
                .all(|k| !t.keys.contains_key(&(a.clone(), k.clone()))),
        "the keys are the target's now",
    )?;
    let next = t.next_entry(&b, config).map(|e| e.occurrence.clone());
    ensure(
        matches!(
            next,
            Some(Occurrence::Child {
                change: ChildChange::Paused { log_seq, .. },
                ..
            }) if log_seq == q1
        ),
        "the target's next entry is the earliest carried one",
    )
}

// A move out of a mission that is ending carries what waits there, so the old
// mission ends without stepping it and the target steps it.
fn move_out_of_an_ending_mission_carries_its_entries(config: &Config) -> Check {
    let mut t = world(false, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    end_by_person(&mut t, &a, config);
    ensure(
        t.missions.get(&a).map(|r| r.status) == Some(Status::Ending),
        "the old mission is ending",
    )?;
    let q = txs::report(&mut t, &s, 1, Report::NeedsYou(true), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    while txs::route(&mut t, config) > 0 {}
    let moved = move_now(&mut t, &s, &a, &b, config)?;
    while txs::route(&mut t, config) > 0 {}
    run(&mut t, &a, &NoScript, config);
    run(&mut t, &b, &NoScript, config);
    ensure(
        t.mailbox
            .values()
            .any(|e| e.mission == b && e.log_seq == Some(q) && e.state == EntryState::Done),
        "the target steps the event the old mission had not",
    )?;
    ensure(
        t.missions.get(&a).map(|r| r.status) == Some(Status::Ended),
        "the old mission ends",
    )?;
    ensure(
        t.children
            .get(&(b.clone(), name("fix")))
            .is_some_and(|r| r.status.live()),
        "the child is the target's, live",
    )?;
    only_left_reaches(&t, &a, &s, moved)
}

// A target that is ending is refused, and the refusal changes nothing: the child's
// waiting entries stay where they are.
fn move_into_an_ending_mission_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    txs::report(&mut t, &s, 1, Report::NeedsYou(true), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    while txs::route(&mut t, config) > 0 {}
    end_by_person(&mut t, &b, config);
    let stays = t.stays.len();
    ensure(
        txs::move_child(&mut t, &s, &a, &b, NOW, config) == Err(MoveRefused::Ending),
        "a move into an ending mission is refused",
    )?;
    ensure(
        waiting_about(&t, &a, "fix").len() == 1 && t.stays.len() == stays,
        "the refused move carries nothing",
    )
}
