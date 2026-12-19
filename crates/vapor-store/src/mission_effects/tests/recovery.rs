// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Lose the actor after claiming a prompt or admitting a launch. Only the
//! receiver and the SQLite file survive. All times are synthetic seconds.

use super::*;
use crate::landings::INBOX_CLAIM_SECS;
use crate::mission_shadow::{ShadowWorker, tests::Fixture};
use serde_json::{Value, json};
use vapor_kernel::shapes::CommandRequest;

const FIRST: &str = "operation-1";
const CLAIM: u64 = 10;
const EXPIRY: u64 = CLAIM + INBOX_CLAIM_SECS;

// No deduplication and no access to the mission's journal. A refused delivery
// is an attempt, an accepted delivery changes the receiver even if repeated.
#[derive(Default, Debug)]
struct Receiver {
    attempts: Vec<String>,
    applied: Vec<String>,
}

impl Receiver {
    fn take(&mut self, store: &VaporStore, at: u64, accept: bool) -> Option<String> {
        let (id, text) = store.inbox_claim("wrapper", at).unwrap()?;
        assert_eq!(text, "synthetic prompt");
        self.attempts.push(id.clone());
        if accept {
            self.applied.push(id.clone());
        }
        Some(id)
    }
}

fn open(file: &Fixture) -> (VaporStore, ShadowWorker) {
    let store = VaporStore::open(&file.path(), "fixture").unwrap();
    store.enable_mission_shadow("fixture").unwrap();
    store.enable_mission_effects().unwrap();
    let mut worker = ShadowWorker::open(&file.path(), "fixture").unwrap();
    worker.enable_command_steps();
    (store, worker)
}

fn admit(store: &VaporStore, mission: &str, id: &str, at: u64) -> AdmissionAnswer {
    let request = CommandRequest {
        request_id: id.into(),
        command: "session.prompt".into(),
        args: json!({"session":"session/child","text":"synthetic prompt"}),
    };
    let answer = store
        .admit_mission_command(mission, CommandWriter::Person, &request, at)
        .unwrap();
    assert_eq!(answer.status, 202, "{answer:?}");
    answer
}

fn receipt(store: &VaporStore, mission: &str, id: &str) -> Value {
    store
        .mission_request(mission, CommandWriter::Person, id)
        .unwrap()
        .body["effect"]
        .clone()
}

// An uncontended actor gets one step per turn. These fixtures have a start,
// at most three commands, and at most one result each.
fn drain(worker: &ShadowWorker) {
    for _ in 0..8 {
        if !worker.step_one().unwrap() {
            return;
        }
    }
    panic!("mission did not drain within eight turns");
}

fn dispatch(
    store: &VaporStore,
    worker: &ShadowWorker,
    mission: &str,
    id: &str,
    at: u64,
) -> MissionEffect {
    drain(worker);
    let mut ready = store.planned_mission_effects_at(2, at).unwrap();
    assert_eq!(ready.len(), 1);
    let action = ready.pop().unwrap();
    let planned = receipt(store, mission, id);
    assert_eq!(planned["state"], "planned");
    assert_eq!(planned["key"], format!("fx={}", action.key));
    assert!(store.start_mission_prompt(&action, at).unwrap());
    assert_eq!(receipt(store, mission, id)["state"], "started");
    action
}

fn interrupted(
    file: &Fixture,
    receiver: &mut Receiver,
    accept: bool,
) -> (MissionEffect, AdmissionAnswer, String) {
    let (store, worker) = open(file);
    let mut task = crate::tests::sample_task("child", "synthetic", 1);
    task.created_at_secs = 1;
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    store.upsert_task(&task).unwrap();
    store.inbox_reader_put("wrapper", 1).unwrap();
    let mission = store
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT mission FROM mission_children WHERE child='session/child'",
            &[],
        )
        .unwrap()[0]
        .get_string(0);
    let answer = admit(&store, &mission, FIRST, 2);
    let action = dispatch(&store, &worker, &mission, FIRST, 3);
    let address = receiver.take(&store, CLAIM, accept).unwrap();
    assert_eq!(address, format!("mission/{mission}#fx={}", action.key));
    if !accept {
        assert!(
            store
                .inbox_settle("wrapper", &address, "refused", CLAIM)
                .unwrap()
        );
    }
    // Lose the acknowledgement of an application, or stop after the refusal
    // reached the inbox. Neither outcome has reached the actor yet.
    assert_eq!(receipt(&store, &mission, FIRST)["state"], "started");
    (action, answer, address)
}

// spec[verify journal.unknown-no-repeat]
#[test]
fn lost_ack_never_repeats_and_a_late_receipt_reconciles_the_same_effect() {
    let mut cases = serde_json::Map::new();
    for allow_requeue in [false, true] {
        let file = Fixture::new();
        let mut receiver = Receiver::default();
        let (action, answer, address) = interrupted(&file, &mut receiver, true);
        let (store, worker) = open(&file);
        let mission = &action.mission;
        assert_eq!(store.observe_mission_prompts(true, CLAIM + 1).unwrap(), 1);
        let unknown = receipt(&store, mission, FIRST);
        assert_eq!(unknown["state"], "unknown");
        assert!(unknown["result"].is_null());
        assert!(
            !store
                .inbox_settle("stale-wrapper", &address, "sent", CLAIM + 2)
                .unwrap()
        );
        assert!(!store.start_mission_prompt(&action, CLAIM + 3).unwrap());
        assert_eq!(admit(&store, mission, FIRST, CLAIM + 4), answer);
        admit(&store, mission, "renamed", CLAIM + 5);
        drain(&worker);
        assert_eq!(
            receipt(&store, mission, "renamed")["reason"],
            "unknown_pending"
        );
        assert!(
            store
                .planned_mission_effects_at(2, EXPIRY)
                .unwrap()
                .is_empty()
        );

        if allow_requeue {
            // Mutant in this temporary file only. Let the ordinary claim timeout
            // requeue this prompt. The receiver must see the same ID twice.
            assert_eq!(store.inner.lock().unwrap().conn.execute(
                "UPDATE session_inbox SET requeue=1 WHERE id=?1 AND state='claimed' AND requeue=0",
                &[address.as_str().into()],
            ).unwrap(), 1);
        }
        assert_eq!(
            receiver.take(&store, EXPIRY, true),
            allow_requeue.then(|| address.clone())
        );
        let expected = if allow_requeue { 2 } else { 1 };
        assert_eq!(
            receiver.attempts,
            vec![address.clone(); expected],
            "{receiver:?}"
        );
        assert_eq!(receiver.applied, receiver.attempts);
        assert_eq!(store.observe_mission_prompts(false, EXPIRY).unwrap(), 0);
        let after_expiry = receipt(&store, mission, FIRST);
        assert_eq!(after_expiry, unknown);

        // Reliable delivery resumes. Give the observer its next turn.
        assert!(
            store
                .inbox_settle("wrapper", &address, "sent", EXPIRY + 1)
                .unwrap()
        );
        assert_eq!(store.observe_mission_prompts(false, EXPIRY + 2).unwrap(), 1);
        let result = receipt(&store, mission, FIRST);
        assert_eq!(result["key"], unknown["key"]);
        assert_eq!(result["state"], "ok");
        assert_eq!(result["result"]["delivered"], true);
        assert_eq!(store.observe_mission_prompts(false, EXPIRY + 3).unwrap(), 0);
        assert!(receiver.take(&store, EXPIRY * 2, true).is_none());

        // A late receipt looks identical after a second application. Join the
        // independent receiver to the journal without exporting keys or text.
        let key = result["key"].as_str().unwrap();
        let target = format!("mission/{mission}#{key}");
        let applications = receiver.applied.iter().filter(|id| **id == target).count();
        let case = if allow_requeue {
            "forced_requeue"
        } else {
            "recovery"
        };
        cases.insert(
            case.into(),
            json!({
                "receipts": [unknown["state"], after_expiry["state"], result["state"]],
                "delivered": result["result"]["delivered"],
                "applications": applications,
            }),
        );
    }
    println!("observation {}", Value::Object(cases));
}

// spec[verify journal.failed-fenced]
// spec[verify journal.unknown-pending]
#[test]
fn an_ambiguous_wrapper_report_cannot_authorize_a_second_delivery() {
    for (outcome, late) in [("left_in_editor", true), ("session_ended", false)] {
        let file = Fixture::new();
        let mut receiver = Receiver::default();
        let (action, _, address) = interrupted(&file, &mut receiver, true);
        let (store, worker) = open(&file);
        let mission = &action.mission;
        if late {
            assert_eq!(store.observe_mission_prompts(true, CLAIM + 1).unwrap(), 1);
        }
        // An older wrapper could report either outcome after sending Enter.
        assert!(
            store
                .inbox_settle("wrapper", &address, outcome, CLAIM + 2)
                .unwrap()
        );
        store.observe_mission_prompts(!late, CLAIM + 3).unwrap();
        assert_eq!(store.observe_mission_prompts(false, CLAIM + 4).unwrap(), 0);

        admit(&store, mission, "renamed", CLAIM + 5);
        drain(&worker);
        for next in store.planned_mission_effects_at(2, EXPIRY).unwrap() {
            store.start_mission_prompt(&next, EXPIRY).unwrap();
        }
        let _ = receiver.take(&store, EXPIRY, true);
        assert_eq!(receiver.applied, [address], "{outcome}");
        assert_eq!(receipt(&store, mission, FIRST)["state"], "unknown");
        assert_eq!(
            receipt(&store, mission, "renamed")["reason"],
            "unknown_pending"
        );
    }
}

#[test]
fn a_confirmed_refusal_allows_a_fresh_request_without_replaying_the_failed_one() {
    let file = Fixture::new();
    let mut receiver = Receiver::default();
    let (action, answer, first) = interrupted(&file, &mut receiver, false);
    let (store, worker) = open(&file);
    let mission = &action.mission;
    assert_eq!(store.observe_mission_prompts(true, CLAIM + 1).unwrap(), 1);
    let failed = receipt(&store, mission, FIRST);
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["reason"], "refused");
    assert_eq!(admit(&store, mission, FIRST, CLAIM + 2), answer);
    admit(&store, mission, "retry", CLAIM + 3);
    dispatch(&store, &worker, mission, "retry", CLAIM + 4);
    let second = receiver.take(&store, CLAIM + 5, true).unwrap();
    assert_ne!(first, second);
    assert!(
        store
            .inbox_settle("wrapper", &second, "sent", CLAIM + 6)
            .unwrap()
    );
    assert_eq!(store.observe_mission_prompts(false, CLAIM + 7).unwrap(), 1);
    assert_eq!(receipt(&store, mission, "retry")["state"], "ok");
    assert_eq!(receipt(&store, mission, FIRST), failed);
    assert_eq!(receiver.attempts, [first, second.clone()]);
    assert_eq!(receiver.applied, [second]);
}

// Record every permission the durable callback gives the host. No launch
// acknowledgement arrives, so capacity must include sessions still starting.
fn launch(store: &VaporStore, action: &MissionEffect, limit: u64, at: u64, host: &mut Vec<String>) {
    let mut task = crate::tests::sample_task(action.target.as_deref().unwrap(), "synthetic", at);
    task.created_at_secs = at;
    task.state = vapor_proto::TaskState::Launching;
    let policy = LaunchPolicy {
        max_parallel: limit,
        ..LaunchPolicy::default()
    };
    if store
        .record_mission_launch(action, &task, &policy, at)
        .unwrap()
    {
        host.push(task.id);
    }
}

// The input here is an admitted command. This exercises the mission's slot
// boundary. Translating trigger firings into such commands is outside it.
#[test]
fn in_flight_launches_count_against_the_mission_limit_across_restart() {
    for (kept, limit) in [(false, 1), (true, 2)] {
        let file = Fixture::new();
        let (store, worker) = open(&file);
        let create = serde_json::from_value(json!({"request_id":"create","kept":kept})).unwrap();
        let created = store
            .create_actor_mission(CommandWriter::Person, &create, 1)
            .unwrap();
        let mission = created.body["mission"].as_str().unwrap();
        let request = |n| CommandRequest {
            request_id: format!("request-{n}"),
            command: "session.start".into(),
            args: json!({"child":{"name":format!("child{n}")},"prompt":{"text":format!("prompt {n}")}}),
        };
        let answers: Vec<_> = (0..=limit)
            .map(|n| {
                let answer = store
                    .admit_mission_command(mission, CommandWriter::Person, &request(n), 2)
                    .unwrap();
                assert_eq!(answer.status, 202);
                answer
            })
            .collect();
        drain(&worker);
        let actions = store.planned_mission_effects_at(4, 3).unwrap();
        assert_eq!(actions.len(), limit + 1);
        let mut host = Vec::new();
        for action in &actions {
            launch(&store, action, limit as u64, 3, &mut host);
        }
        let allowed: Vec<_> = actions
            .iter()
            .take(limit)
            .map(|a| a.target.clone().unwrap())
            .collect();
        assert_eq!(host, allowed);
        assert_eq!(
            host.iter().collect::<std::collections::BTreeSet<_>>().len(),
            limit
        );
        drop((worker, store));

        let (store, worker) = open(&file);
        for (n, answer) in answers.iter().enumerate() {
            assert_eq!(
                store
                    .admit_mission_command(mission, CommandWriter::Person, &request(n), 4)
                    .unwrap(),
                *answer
            );
        }
        drain(&worker);
        let last = &actions[limit];
        let waiting = store.planned_mission_effects_at(4, 5).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].key, last.key);
        for action in &actions {
            launch(&store, action, limit as u64, 5, &mut host);
        }
        assert_eq!(host, allowed);
        assert_eq!(
            receipt(&store, mission, &request(limit).request_id)["reason"],
            "waiting_slot"
        );
        assert!(
            store
                .get_task(last.target.as_deref().unwrap())
                .unwrap()
                .is_none()
        );
        if kept {
            // Raising the kept mission's limit lets this same request reach the host.
            launch(&store, last, limit as u64 + 1, 6, &mut host);
            assert_eq!(host.len(), limit + 1);
            assert_eq!(host.last(), last.target.as_ref());
        }
    }
}

// These are balances at admission, independent of how running turns are metered.
#[test]
fn a_replayed_launch_reserves_the_remaining_fuel_once_or_refuses_exhaustion() {
    let file = Fixture::new();
    let (store, worker) = open(&file);
    let mut host = Vec::new();
    let mut actions = Vec::new();
    for (id, spent) in [
        ("below", Some(99_i64)),
        ("equal", Some(100)),
        ("over", Some(101)),
        ("no-budget", None),
    ] {
        let action = keyed_start(&store, id, spent.is_some());
        if let Some(amount) = spent {
            store.inner.lock().unwrap().conn.execute(
                "INSERT INTO mission_budgets(owner,budget_id,limit_microfuel,spent,window_start,start_floor)
                 VALUES(?1,'day',100,?2,0,0)",
                &[action.mission.as_str().into(), amount.into()],
            ).unwrap();
        }
        launch(&store, &action, 1, 2, &mut host);
        actions.push((id, action));
    }
    drop((worker, store));
    let (store, _worker) = open(&file);
    for (id, action) in &actions {
        launch(&store, action, 1, 3, &mut host);
        let target = action.target.as_deref().unwrap();
        let admitted = matches!(*id, "below" | "no-budget");
        assert_eq!(
            host.iter().filter(|s| s.as_str() == target).count(),
            usize::from(admitted)
        );
        assert_eq!(store.get_task(target).unwrap().is_some(), admitted);
        let outcome = receipt(&store, "root", id);
        if admitted {
            assert_eq!(outcome["state"], "started");
        } else {
            assert_eq!(outcome["reason"], "fuel");
        }
    }
    let rows = store
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT owner,amount FROM mission_budget_entries WHERE movement='reserve'",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get_string(0), actions[0].1.mission);
    assert_eq!(rows[0].get_i64(1), 1);
}
