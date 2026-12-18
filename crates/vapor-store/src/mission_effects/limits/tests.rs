// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::mission_effects::{CommandWriter::Person, LaunchPolicy, MissionEffect};

const HOST: &str = "fixture";
fn store() -> VaporStore {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    db.enable_mission_shadow(HOST).unwrap();
    db.enable_mission_effects().unwrap();
    db
}
fn create(db: &VaporStore, key: &str) -> MissionEffect {
    let start = serde_json::from_value(json!({"request_id":key,"kept":true,
        "start":{"prompt":{"text":"synthetic"}}}))
    .unwrap();
    let answer = db.create_actor_mission(Person, &start, 1).unwrap();
    assert_eq!(answer.status, 201);
    db.planned_mission_effects(16)
        .unwrap()
        .into_iter()
        .find(|effect| effect.mission == answer.body["mission"])
        .unwrap()
}
fn request(db: &VaporStore, mission: &str, body: &Request) -> AdmissionAnswer {
    db.mission_limit_request(Person, mission, body, 3, 4096, |_, _| Some(12))
        .unwrap()
}
fn preview(revision: u64, limit: u64) -> Request {
    Request::Preview {
        host_id: HOST.into(),
        expected_revision: revision,
        starts_per_hour: limit,
    }
}
fn id(proposal: &AdmissionAnswer) -> String {
    assert_eq!(proposal.status, 200);
    proposal.body["proposal_id"].as_str().unwrap().into()
}
fn accept(proposal: &AdmissionAnswer) -> Request {
    Request::Accept {
        host_id: HOST.into(),
        proposal_id: id(proposal),
    }
}
fn query(db: &VaporStore, sql: &str) -> u64 {
    db.inner.lock().unwrap().conn.query(sql, &[]).unwrap()[0].get_u64(0)
}
fn change(db: &VaporStore, sql: &str) {
    db.inner.lock().unwrap().conn.exec_batch(sql).unwrap()
}

#[test]
fn explicit_person_gate_and_exact_proposal_are_required() {
    let db = store();
    let mission = &create(&db, "actor").mission;
    let body = preview(1, 4);
    assert_eq!(request(&db, mission, &body).status, 404);
    db.enable_mission_limit_edits().unwrap();
    assert_eq!(request(&db, "root", &body).status, 404);
    assert_eq!(
        db.mission_limit_request(
            CommandWriter::Session("agent"),
            mission,
            &body,
            2,
            4096,
            |_, _| Some(12)
        )
        .unwrap()
        .status,
        403
    );
    for n in [0, 12, 13, 60, 61] {
        assert_ne!(request(&db, mission, &preview(1, n)).status, 200)
    }
    assert_eq!(request(&db, mission, &preview(2, 4)).status, 409);
    let first = request(&db, mission, &body);
    assert_eq!(first, request(&db, mission, &body));
    assert_eq!(first.body["review"]["effective_before"], 12);
    assert_eq!(first.body["review"]["starts_per_hour"], 4);
    assert_eq!(query(&db, "SELECT count(*) FROM definition_versions"), 0);
    assert_eq!(query(&db, "SELECT count(*) FROM mission_steps"), 1);
    let discard = Request::Discard {
        host_id: HOST.into(),
        proposal_id: id(&first),
    };
    assert_eq!(request(&db, mission, &discard).body["status"], "discarded");
    assert_eq!(request(&db, mission, &accept(&first)).status, 409);
    let second = request(&db, mission, &body);
    assert_ne!(id(&first), id(&second));
    assert_eq!(request(&db, mission, &accept(&first)).status, 404);
    let action = accept(&second);
    let applied = request(&db, mission, &action);
    assert_eq!(applied.body["status"], "applied");
    assert_eq!(request(&db, mission, &action), applied);
    assert_eq!(
        query(
            &db,
            "SELECT count(*) FROM mission_steps WHERE entry_kind='program_patch'"
        ),
        1
    );
    assert_eq!(query(&db, "SELECT count(*) FROM definition_versions"), 2);
    assert_eq!(query(&db, "SELECT count(*) FROM mission_budget_entries"), 0);
    assert_eq!(request(&db, mission, &preview(2, 5)).status, 409);
    let third = request(&db, mission, &preview(2, 2));
    assert_eq!(third.body["review"]["effective_before"], 4);
    assert_eq!(request(&db, mission, &accept(&third)).status, 200);
    assert_eq!(request(&db, mission, &action), applied);
    assert_eq!(query(&db, "SELECT count(*) FROM definition_versions"), 3);
    assert_eq!(query(&db, "SELECT count(*) FROM mission_limit_reviews"), 2);
}

#[test]
fn pending_control_rolls_back_or_refuses_a_moved_actor() {
    let db = store();
    db.enable_mission_limit_edits().unwrap();
    let mission = &create(&db, "control").mission;
    change(
        &db,
        "UPDATE mission_actors SET status='paused',pause_reason='waiting_fuel'",
    );
    let a = accept(&request(&db, mission, &preview(1, 4)));
    change(
        &db,
        "CREATE TRIGGER interrupt_test BEFORE INSERT ON mission_steps
        WHEN NEW.entry_kind='program_patch' BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    );
    assert!(
        db.mission_limit_request(Person, mission, &a, 3, 4096, |_, _| Some(12))
            .is_err()
    );
    assert_eq!(query(&db, "SELECT count(*) FROM definition_versions"), 0);
    assert_eq!(query(&db, "SELECT count(*) FROM definitions"), 0);
    assert_eq!(
        query(
            &db,
            "SELECT count(*) FROM mission_mailbox WHERE lane='control'"
        ),
        0
    );
    assert_eq!(query(&db, "SELECT revision FROM mission_actors"), 1);
    change(
        &db,
        "DROP TRIGGER interrupt_test; UPDATE mission_actors SET claim=claim+1",
    );
    assert_eq!(request(&db, mission, &a).status, 409);
    let fresh = accept(&request(&db, mission, &preview(1, 4)));
    assert_eq!(request(&db, mission, &fresh).status, 200);
    assert_eq!(
        query(
            &db,
            "SELECT count(*) FROM mission_actors WHERE status='paused'
        AND pause_reason='waiting_fuel' AND revision=2 AND step=2"
        ),
        1
    );
}

#[test]
fn a_tightened_pin_binds_a_previously_selected_start_without_relaxing_project_limits() {
    for (cap, inherited, corrupt, expected) in [
        (1, 12, None, Some("rate")),
        (4, 1, None, Some("rate")),
        (
            4,
            12,
            Some("UPDATE definition_heads SET revision=revision+1"),
            Some("settings"),
        ),
        (
            4,
            12,
            Some("UPDATE definition_versions SET diff='[]'"),
            Some("settings"),
        ),
        (
            4,
            12,
            Some("UPDATE definitions SET kind='program'"),
            Some("settings"),
        ),
        (4, 12, None, None),
    ] {
        let db = store();
        db.enable_mission_limit_edits().unwrap();
        let effect = create(&db, "selected");
        let mission = &effect.mission;
        change(
            &db,
            "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,
             args_digest,grant_id,source,issuer,subject,state,created,started_at)
             SELECT mission,'prior',claim,step,1,command,class,args,args_digest,grant_id,source,
             issuer,subject,'ok',1,1 FROM mission_effects",
        );
        let proposal = request(&db, mission, &preview(1, cap));
        assert_eq!(request(&db, mission, &accept(&proposal)).status, 200);
        if let Some(statement) = corrupt {
            change(&db, statement)
        }
        db.inner.lock().unwrap().mission_limit_edits_enabled = false;
        let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
        let policy = LaunchPolicy {
            starts_per_hour: inherited,
            ..LaunchPolicy::default()
        };
        assert_eq!(
            db.record_mission_launch(&effect, &task, &policy, 5)
                .unwrap(),
            expected.is_none()
        );
        assert_eq!(db.get_task(&task.id).unwrap().is_some(), expected.is_none());
        if let Some(reason) = expected {
            assert_eq!(
                db.mission_request("root", Person, "selected").unwrap().body["effect"]["reason"],
                reason
            );
        }
    }
}

#[test]
fn reused_definition_must_match_the_reviewed_bytes_kind_and_length() {
    for hourly in [None, Some(4)] {
        for mutation in [
            "body=zeroblob(bytes)",
            "bytes=0",
            "kind='program'",
            "kind='definition'",
        ] {
            let db = store();
            db.enable_mission_limit_edits().unwrap();
            let mission = &create(&db, "collision").mission;
            let proposal = request(&db, mission, &preview(1, 4));
            let doc = json!({"settings":{"limits":control::limits(hourly)},"vapor":"definition/1","vocabulary":1}).to_string().into_bytes();
            db.inner.lock().unwrap().conn.execute(
                "INSERT INTO definitions(hash,kind,body,bytes,created) VALUES(?1,'definition',?2,?3,1)",
                &[definition_hash(&doc).into(), doc.clone().into(),(doc.len() as u64).into()],
            ).unwrap();
            change(&db, &format!("UPDATE definitions SET {mutation}"));
            let result =
                db.mission_limit_request(Person, mission, &accept(&proposal), 3, 4096, |_, _| {
                    Some(12)
                });
            if mutation == "kind='definition'" {
                assert_eq!(result.unwrap().body["status"], "applied");
                assert_eq!(query(&db, "SELECT count(*) FROM definitions"), 2);
                continue;
            }
            assert!(result.is_err(), "reused {hourly:?} with {mutation}");
            assert_eq!(query(&db, "SELECT count(*) FROM definitions"), 1);
            assert_eq!(query(&db, "SELECT count(*) FROM definition_versions"), 0);
            assert_eq!(query(&db, "SELECT count(*) FROM definition_heads"), 0);
            assert_eq!(
                query(
                    &db,
                    "SELECT count(*) FROM mission_mailbox WHERE lane='control'"
                ),
                0
            );
            assert_eq!(
                query(
                    &db,
                    "SELECT count(*) FROM mission_limit_reviews WHERE status='proposed'"
                ),
                1
            );
            assert_eq!(query(&db, "SELECT revision FROM mission_actors"), 1);
        }
    }
}

#[test]
fn a_reviewed_single_slot_cannot_be_widened_by_a_stale_dispatch_policy() {
    let db = store();
    db.enable_mission_limit_edits().unwrap();
    let effect = create(&db, "parallel");
    let mission = &effect.mission;
    let proposal = request(&db, mission, &preview(1, 4));
    assert_eq!(request(&db, mission, &accept(&proposal)).status, 200);
    change(&db,
        "INSERT INTO core_tasks(id,record_json,hlc,updated_at_secs) VALUES('other','{}','0',1);
         INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,role)
         SELECT id,'extra','session/other','session','adopted',1,'running','other' FROM mission_actors;");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    let wider = LaunchPolicy {
        max_parallel: 2,
        ..LaunchPolicy::default()
    };
    assert!(!db.record_mission_launch(&effect, &task, &wider, 5).unwrap());
    assert!(db.get_task(&task.id).unwrap().is_none());
    let receipt = db.mission_request("root", Person, "parallel").unwrap();
    assert_eq!(receipt.body["effect"]["reason"], "waiting_slot");
    change(
        &db,
        "UPDATE mission_children SET status='exited' WHERE child='session/other'",
    );
    assert!(db.record_mission_launch(&effect, &task, &wider, 7).unwrap());
}
