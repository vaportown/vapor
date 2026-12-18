// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

mod recovery;

// Perform the destructive inbox migration and column additions once. As with
// the default in-memory template, each caller owns its database and witness.
// Keep the upgrade, persistence and recovery cases on the ordinary open path.
pub(super) fn actor_fixture(host: &str) -> VaporStore {
    static EMPTY: std::sync::OnceLock<VaporStore> = std::sync::OnceLock::new();
    let empty = EMPTY.get_or_init(|| {
        let db = VaporStore::open_in_memory("template").unwrap();
        db.enable_mission_shadow("template").unwrap();
        db.enable_mission_effects().unwrap();
        db
    });
    let conn = SqliteConn::open_in_memory().unwrap();
    let (conn, fts) = {
        let source = empty.inner.lock().unwrap();
        (conn.copy_from(&source.conn).unwrap(), source.fts5_enabled)
    };
    let db = crate::template::finish_memory(conn, host, fts, false).unwrap();
    db.enable_mission_shadow(host).unwrap();
    db.enable_mission_effects().unwrap();
    db
}

#[test]
fn copied_actor_stores_have_the_upgraded_schema_and_independent_authority() {
    let first = actor_fixture("alpha");
    let upgraded = VaporStore::open_in_memory("alpha").unwrap();
    upgraded.enable_mission_shadow("alpha").unwrap();
    upgraded.enable_mission_effects().unwrap();
    let read = |store: &VaporStore, sql: &str| {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .query(sql, &[])
            .unwrap()
            .into_iter()
            .map(|row| row.get_string(0))
            .collect::<Vec<_>>()
    };
    let schema = "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name";
    assert_eq!(read(&first, schema), read(&upgraded, schema));
    first
        .inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("DROP TABLE session_inbox")
        .unwrap();
    let second = actor_fixture("beta");
    assert_eq!(read(&second, schema), read(&upgraded, schema));
    for sql in [
        "SELECT value FROM _vapor_meta WHERE key='events_log_id'",
        "SELECT stamp FROM view_witness.session_view_witness_v1",
    ] {
        let a = read(&first, sql);
        let b = read(&second, sql);
        assert_eq!((a.len(), b.len()), (1, 1));
        assert_ne!(a, b);
    }
    for (db, owner) in [(&first, "alpha"), (&second, "beta")] {
        assert_eq!(db.inner.lock().unwrap().effects_host(), Some(owner));
    }
}

#[test]
fn upgrading_an_inbox_preserves_ordinary_claims_and_prevents_repeat_of_effect_prompts() {
    let store = VaporStore::open_in_memory("fixture").unwrap();
    let send = crate::landings::InboxPut {
        id: "ordinary",
        session: "record",
        wrapper_session: "wrapper",
        text: "first",
        source: "landing",
    };
    store.inbox_put(&send, 100).unwrap();
    assert!(store.inbox_claim("wrapper", 101).unwrap().is_some());
    store.enable_mission_shadow("fixture").unwrap();
    store.enable_mission_effects().unwrap();
    store.enable_mission_effects().unwrap();
    assert_eq!(
        store.inbox_claim("wrapper", 999).unwrap().unwrap().0,
        "ordinary"
    );
    assert!(
        store
            .inbox_settle("wrapper", "ordinary", "sent", 1000)
            .unwrap()
    );
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO session_inbox(id,session,wrapper_session,text,source,state,created,requeue)
                 VALUES ('effect','record','wrapper','synthetic','mission','queued',1001,0)",
                &[],
            )
            .unwrap();
    }
    assert_eq!(
        store.inbox_claim("wrapper", 1002).unwrap().unwrap().0,
        "effect"
    );
    assert!(store.inbox_claim("wrapper", 9999).unwrap().is_none());
    assert!(
        store
            .inbox_settle("wrapper", "effect", "sent", 10000)
            .unwrap()
    );
}

#[test]
fn replay_checks_issuer_and_digest_before_the_missions_current_status() {
    let store = actor_fixture("fixture");
    store
        .upsert_task(&crate::tests::sample_task("child", "synthetic", 1))
        .unwrap();
    let mission = {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .query("SELECT id FROM mission_actors", &[])
            .unwrap()[0]
            .get_string(0)
    };
    let request = vapor_kernel::shapes::CommandRequest {
        request_id: "repeat".into(),
        command: "state.set".into(),
        args: serde_json::json!({"path":"/test","value":true}),
    };
    let accepted = store
        .admit_mission_command(&mission, CommandWriter::Person, &request, 2)
        .unwrap();
    assert_eq!(accepted.status, 202);
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute("UPDATE mission_actors SET status='ended'", &[])
            .unwrap();
    }
    assert_eq!(
        store
            .admit_mission_command(&mission, CommandWriter::Person, &request, 3)
            .unwrap(),
        accepted
    );
    let different = vapor_kernel::shapes::CommandRequest {
        args: serde_json::json!({"path":"/other","value":true}),
        ..request.clone()
    };
    assert_eq!(
        store
            .admit_mission_command(&mission, CommandWriter::Person, &different, 3)
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        store
            .admit_mission_command(&mission, CommandWriter::Session("child"), &request, 3)
            .unwrap()
            .status,
        403
    );
    let inner = store.inner.lock().unwrap();
    assert_eq!(
        inner
            .conn
            .query("SELECT count(*) FROM mission_requests", &[])
            .unwrap()[0]
            .get_u64(0),
        1
    );
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM mission_mailbox WHERE kind='command'",
                &[]
            )
            .unwrap()[0]
            .get_u64(0),
        1
    );
}

#[test]
fn creation_and_its_first_start_roll_back_and_replay_together() {
    let store = actor_fixture("fixture");
    let request: vapor_kernel::shapes::MissionStartRequest =
        serde_json::from_value(serde_json::json!({
            "request_id":"new-run","start":{"prompt":{"text":"synthetic"}}
        }))
        .unwrap();
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .exec_batch(
                "CREATE TRIGGER interrupt_first_effect BEFORE INSERT ON mission_effects
                 BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END",
            )
            .unwrap();
    }
    assert!(
        store
            .create_actor_mission(CommandWriter::Person, &request, 1)
            .is_err()
    );
    {
        let inner = store.inner.lock().unwrap();
        for table in [
            "mission_actors",
            "mission_children",
            "mission_mailbox",
            "mission_steps",
            "mission_effects",
            "mission_requests",
        ] {
            assert_eq!(
                inner
                    .conn
                    .query(&format!("SELECT count(*) FROM {table}"), &[])
                    .unwrap()[0]
                    .get_i64(0),
                0
            );
        }
        inner
            .conn
            .exec_batch("DROP TRIGGER interrupt_first_effect")
            .unwrap();
    }
    let first = store
        .create_actor_mission(CommandWriter::Person, &request, 2)
        .unwrap();
    assert_eq!(first.status, 201);
    assert!(
        first.body["session"]
            .as_str()
            .unwrap()
            .starts_with("session/")
    );
    assert_eq!(
        store
            .create_actor_mission(CommandWriter::Person, &request, 3)
            .unwrap(),
        first
    );
    assert_eq!(
        store
            .create_actor_mission(CommandWriter::Session("child"), &request, 3)
            .unwrap()
            .status,
        403
    );
    let inner = store.inner.lock().unwrap();
    let effect = inner
        .conn
        .query("SELECT key,state,target FROM mission_effects", &[])
        .unwrap();
    assert_eq!(effect.len(), 1);
    assert_eq!(
        (effect[0].get_string(0), effect[0].get_string(1)),
        ("1:1.0".into(), "planned".into())
    );
}

#[test]
fn a_prompt_is_started_with_its_inbox_row_and_recovery_fences_only_untaken_requests() {
    let store = actor_fixture("fixture");
    let mut task = crate::tests::sample_task("child", "synthetic", 1);
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    store.upsert_task(&task).unwrap();
    store.inbox_reader_put("wrapper", 1).unwrap();
    let mission = {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .query("SELECT mission FROM mission_children", &[])
            .unwrap()[0]
            .get_string(0)
    };
    let add = |step: u64| {
        let key = format!("1:{step}.0");
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,
                 grant_id,source,issuer,subject,state,created,target,generation)
                 VALUES(?1,?2,1,?3,0,'session.prompt@1','outside','{\"text\":\"synthetic\"}','fixture',
                        'person','command','person','session/child','planned',1,'child',1)",
                &[mission.as_str().into(), key.into(), step.into()],
            )
            .unwrap();
    };
    add(1);
    let first = store.planned_mission_effects(4).unwrap().pop().unwrap();
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .exec_batch(
                "CREATE TRIGGER crash_before_start BEFORE UPDATE OF state ON mission_effects
                 WHEN NEW.state='started' BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END;",
            )
            .unwrap();
    }
    assert!(store.start_mission_prompt(&first, 2).is_err());
    assert!(store.inbox("child").unwrap().is_empty());
    {
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("DROP TRIGGER crash_before_start")
            .unwrap();
    }
    assert!(store.start_mission_prompt(&first, 3).unwrap());
    assert!(!store.start_mission_prompt(&first, 4).unwrap());
    assert_eq!(store.observe_mission_prompts(true, 5).unwrap(), 1);
    assert!(store.inbox_claim("wrapper", 6).unwrap().is_none());
    assert!(
        !store
            .inbox_settle("wrapper", &format!("mission/{mission}#fx=1:1.0"), "sent", 7)
            .unwrap()
    );

    add(2);
    let second = store.planned_mission_effects(4).unwrap().pop().unwrap();
    assert!(store.start_mission_prompt(&second, 10).unwrap());
    let (message, _) = store.inbox_claim("wrapper", 11).unwrap().unwrap();
    assert_eq!(store.observe_mission_prompts(true, 12).unwrap(), 1);
    assert!(store.inbox_claim("wrapper", 999).unwrap().is_none());
    let ordinary = crate::landings::InboxPut {
        id: "ordinary",
        session: "child",
        wrapper_session: "wrapper",
        source: "landing",
        text: "next",
    };
    store.inbox_put(&ordinary, 1000).unwrap();
    assert_eq!(
        store.inbox_claim("wrapper", 1001).unwrap().unwrap().0,
        "ordinary"
    );
    assert!(
        store
            .inbox_settle("wrapper", &message, "sent", 1002)
            .unwrap()
    );
    assert_eq!(store.observe_mission_prompts(false, 1003).unwrap(), 1);
    assert!(
        store
            .inbox_settle("wrapper", "ordinary", "sent", 1004)
            .unwrap()
    );
    for (step, outcome, state, reason) in [
        (3, "left_in_editor", "failed", "left_in_editor"),
        (4, "refused", "failed", "refused"),
        (5, "session_ended", "failed", "ended"),
        (6, "unconfirmed", "unknown", "unclear"),
    ] {
        add(step);
        let action = store.planned_mission_effects(4).unwrap().pop().unwrap();
        assert!(store.start_mission_prompt(&action, 1010).unwrap());
        let (message, _) = store.inbox_claim("wrapper", 1011).unwrap().unwrap();
        assert!(
            store
                .inbox_settle("wrapper", &message, outcome, 1012)
                .unwrap()
        );
        assert_eq!(store.observe_mission_prompts(false, 1013).unwrap(), 1);
        assert_eq!(store.observe_mission_prompts(false, 1014).unwrap(), 0);
        let inner = store.inner.lock().unwrap();
        let result = inner
            .conn
            .query(
                "SELECT state,reason FROM mission_effects WHERE step=?1",
                &[step.into()],
            )
            .unwrap();
        assert_eq!(
            (result[0].get_string(0), result[0].get_string(1)),
            (state.to_owned(), reason.to_owned())
        );
    }
    let inner = store.inner.lock().unwrap();
    let rows = inner
        .conn
        .query(
            "SELECT state,resolved_by FROM mission_effects ORDER BY step",
            &[],
        )
        .unwrap();
    assert_eq!(
        (
            rows[0].get_string(0),
            rows[1].get_string(0),
            rows[1].get_string(1)
        ),
        ("failed".into(), "ok".into(), "observe".into())
    );
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM notifications WHERE kind='problem' AND state='resolved'",
                &[]
            )
            .unwrap()[0]
            .get_u64(0),
        1
    );
}

fn keyed_fixture(store: &VaporStore, request_id: &str) -> MissionEffect {
    keyed_start(store, request_id, false)
}

fn keyed_start(store: &VaporStore, request_id: &str, kept: bool) -> MissionEffect {
    let request = serde_json::from_value(serde_json::json!({
        "request_id":request_id,"kept":kept,"start":{"prompt":{"text":"synthetic"}}
    }))
    .unwrap();
    let answer = store
        .create_actor_mission(CommandWriter::Person, &request, 1)
        .unwrap();
    assert_eq!(answer.status, 201);
    store
        .planned_mission_effects(32)
        .unwrap()
        .into_iter()
        .find(|e| Some(e.mission.as_str()) == answer.body["mission"].as_str())
        .unwrap()
}

// spec[verify mission.fuel.parts] spec[verify mission.fuel.daily-weekly]
#[test]
fn a_session_start_leaves_the_summary_allowance_to_the_summary() {
    // A grant can be fully reserved for a pending call, or large enough to
    // fund the whole session. Neither affects the session's own allowance.
    for (grant, pending) in [(500_000_i64, 500_000_i64), (10_000_000, 0)] {
        let store = actor_fixture("fixture");
        let effect = keyed_fixture(&store, "session");
        let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
        store.inner.lock().unwrap().conn.execute(
            "INSERT INTO mission_budgets(owner,budget_id,limit_microfuel,reserved,window_start)
             VALUES(?1,'turn.summarize',?2,?3,0), (?1,'daily',7000000,0,0), (?1,'weekly',14000000,0,0)",
            &[effect.mission.as_str().into(), grant.into(), pending.into()],
        ).unwrap();
        assert!(
            store
                .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 3)
                .unwrap()
        );
        let inner = store.inner.lock().unwrap();
        let rows = inner
            .conn
            .query(
                "SELECT b.budget_id,b.reserved,count(e.seq) FROM mission_budgets b
                 LEFT JOIN mission_budget_entries e ON b.owner=e.owner AND b.budget_id=e.budget_id
                 GROUP BY b.budget_id ORDER BY b.budget_id",
                &[],
            )
            .unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r.get_string(0), r.get_i64(1), r.get_i64(2)))
                .collect::<Vec<_>>(),
            [
                ("daily".to_owned(), 7_000_000, 1),
                ("turn.summarize".to_owned(), pending, 0),
                ("weekly".to_owned(), 7_000_000, 1)
            ]
        );
    }
}

#[test]
fn a_zero_start_floor_does_not_make_spent_fuel_available() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "empty");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    store.inner.lock().unwrap().conn.execute(
        "INSERT INTO mission_budgets(owner,budget_id,limit_microfuel,spent,window_start,start_floor)
         VALUES(?1,'daily',100,100,0,0)",
        &[effect.mission.as_str().into()],
    ).unwrap();
    assert!(
        !store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 3)
            .unwrap()
    );
    assert_eq!(
        store
            .mission_request("root", CommandWriter::Person, "empty")
            .unwrap()
            .body["effect"]["reason"],
        "fuel"
    );
    assert!(store.get_task(&task.id).unwrap().is_none());
}

#[test]
fn a_keyed_launch_commits_its_reservation_stay_and_record_exactly_once() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "launch");
    let revision = || {
        store
            .inner
            .lock()
            .unwrap()
            .conn
            .query(
                "SELECT revision FROM mission_actors WHERE id=?1",
                &[effect.mission.as_str().into()],
            )
            .unwrap()[0]
            .get_u64(0)
    };
    let planned_revision = revision();
    let mut task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_budgets(owner,budget_id,limit_microfuel,spent,window_start)
                 VALUES(?1,'weekly',9000000,2000000,0)",
                &[effect.mission.as_str().into()],
            )
            .unwrap();
        inner
            .conn
            .exec_batch(
                "CREATE TRIGGER interrupted_stay BEFORE INSERT ON mission_child_stays
                 BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END",
            )
            .unwrap();
    }
    assert!(
        store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 10)
            .is_err()
    );
    {
        let inner = store.inner.lock().unwrap();
        for table in [
            "mission_child_stays",
            "core_tasks",
            "mission_budget_entries",
        ] {
            assert_eq!(
                inner
                    .conn
                    .query(&format!("SELECT count(*) FROM {table}"), &[])
                    .unwrap()[0]
                    .get_i64(0),
                0
            );
        }
        assert_eq!(
            inner
                .conn
                .query("SELECT reserved FROM mission_budgets", &[])
                .unwrap()[0]
                .get_i64(0),
            0
        );
        inner
            .conn
            .exec_batch("DROP TRIGGER interrupted_stay")
            .unwrap();
    }
    assert!(
        store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 11)
            .unwrap()
    );
    assert!(
        !store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 12)
            .unwrap()
    );
    assert!(
        revision() > planned_revision,
        "starting invalidates a previously prepared step"
    );
    let started_revision = revision();
    assert!(
        !store
            .refuse_unstarted_launch(&effect, LaunchRefusal::Dispatch, 13)
            .unwrap()
    );
    assert_eq!(store.observe_mission_sessions(20, 139).unwrap(), 0);
    assert_eq!(store.observe_mission_sessions(20, 140).unwrap(), 1);
    assert!(
        revision() > started_revision,
        "settling invalidates a previously prepared step"
    );
    assert_eq!(store.observe_mission_sessions(20, 141).unwrap(), 0);
    task.session_id = Some(vapor_proto::SessionId("synthetic-wrapper".into()));
    task.updated_at_secs = 142;
    store.upsert_task(&task).unwrap();
    assert_eq!(store.observe_mission_sessions(20, 142).unwrap(), 1);
    let read = store
        .mission_request("root", CommandWriter::Person, "launch")
        .unwrap();
    assert_eq!(read.body["effect"]["key"], "fx=1:1.0");
    assert_eq!(read.body["effect"]["state"], "ok");
    assert_eq!(read.body["entry"], "done");
    assert_eq!(read.body["step"], 1);
    assert_eq!(
        store
            .mission_request("root", CommandWriter::Session("child"), "launch")
            .unwrap()
            .status,
        404
    );
    let inner = store.inner.lock().unwrap();
    assert_eq!(
        inner
            .conn
            .query("SELECT reserved FROM mission_budgets", &[])
            .unwrap()[0]
            .get_i64(0),
        7000000
    );
    assert_eq!(
        inner
            .conn
            .query("SELECT count(*) FROM mission_budget_entries", &[])
            .unwrap()[0]
            .get_i64(0),
        1
    );
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM notifications WHERE state!='resolved'",
                &[]
            )
            .unwrap()[0]
            .get_i64(0),
        0
    );
}

#[test]
fn a_denied_or_moved_launch_creates_no_reservation_and_stops_recheck_membership() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "budget");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_budgets(owner,budget_id,limit_microfuel,window_start)
                 VALUES(?1,'weekly',1,0)",
                &[effect.mission.as_str().into()],
            )
            .unwrap();
    }
    assert!(
        !store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    let moved = keyed_fixture(&store, "moved");
    let task = crate::tests::sample_task(moved.target.as_deref().unwrap(), "synthetic", 3);
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "UPDATE mission_children SET generation=2 WHERE mission=?1",
                &[moved.mission.as_str().into()],
            )
            .unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,
                 grant_id,source,issuer,subject,state,created,target,generation)
                 VALUES(?1,'1:2.0',1,2,0,'session.stop@1','outside','{}','-','person','command','person',?2,'planned',2,?2,1)",
                &[moved.mission.as_str().into(), task.id.as_str().into()],
            )
            .unwrap();
    }
    assert!(
        !store
            .record_mission_launch(&moved, &task, &LaunchPolicy::default(), 3)
            .unwrap()
    );
    let stop = store.planned_mission_effects(4).unwrap().pop().unwrap();
    assert!(!store.begin_mission_stop(&stop, false, 3).unwrap());
    let inner = store.inner.lock().unwrap();
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM mission_effects WHERE reason='moved'",
                &[]
            )
            .unwrap()[0]
            .get_i64(0),
        2
    );
    for table in [
        "core_tasks",
        "mission_child_stays",
        "mission_budget_entries",
    ] {
        assert_eq!(
            inner
                .conn
                .query(&format!("SELECT count(*) FROM {table}"), &[])
                .unwrap()[0]
                .get_i64(0),
            0
        );
    }
}

#[test]
fn journal_pruning_keeps_an_uncertain_action_its_step_and_its_session_history() {
    let store = actor_fixture("fixture");
    let action = keyed_fixture(&store, "uncertain");
    let known = keyed_fixture(&store, "known");
    let task = crate::tests::sample_task(action.target.as_deref().unwrap(), "synthetic", 2);
    assert!(
        store
            .record_mission_launch(&action, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    assert_eq!(store.observe_mission_sessions(0, 200).unwrap(), 1);
    assert!(
        store
            .refuse_unstarted_launch(&known, LaunchRefusal::Dispatch, 2)
            .unwrap()
    );
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute("UPDATE mission_actors SET status='ended',ended_at=3", &[])
            .unwrap();
    }
    let late = 90 * 86400;
    assert_eq!(
        store.prune_mission_journal_until(late, &|| true).unwrap(),
        0
    );
    assert!(store.prune_mission_journal_until(late, &|| false).unwrap() > 0);
    assert_eq!(
        store.prune_mission_journal_until(late, &|| false).unwrap(),
        0
    );
    let inner = store.inner.lock().unwrap();
    let remaining = inner
        .conn
        .query(
            "SELECT e.state,s.mission FROM mission_effects e JOIN mission_steps s
             ON s.mission=e.mission AND s.step=e.step AND s.claim=e.claim",
            &[],
        )
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].get_string(0), "unknown");
    assert_eq!(remaining[0].get_string(1), action.mission);
    assert_eq!(
        inner
            .conn
            .query("SELECT count(*) FROM mission_child_stays", &[])
            .unwrap()[0]
            .get_u64(0),
        1
    );
    assert_eq!(
        inner
            .conn
            .query("SELECT count(*) FROM core_tasks", &[])
            .unwrap()[0]
            .get_u64(0),
        1
    );
}

#[test]
fn timers_child_creation_and_reports_commit_through_the_command_mailbox() {
    let directory = crate::mission_shadow::tests::Fixture::new();
    let path = directory.path();
    let store = VaporStore::open(&path, "fixture").unwrap();
    store.enable_mission_shadow("fixture").unwrap();
    store.enable_mission_effects().unwrap();
    let request = serde_json::from_value(serde_json::json!({"request_id":"local"})).unwrap();
    let created = store
        .create_actor_mission(CommandWriter::Person, &request, 1)
        .unwrap();
    let id = created.body["mission"].as_str().unwrap();
    let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "fixture").unwrap();
    worker.enable_command_steps();
    let command = |rid: &str, command: &str, args: serde_json::Value| {
        let body = vapor_kernel::shapes::CommandRequest {
            request_id: rid.into(),
            command: command.into(),
            args,
        };
        let admitted = store
            .admit_mission_command(id, CommandWriter::Person, &body, 10)
            .unwrap();
        assert_eq!(admitted.status, 202);
        while worker.step_one().unwrap() {}
        store
            .mission_request(id, CommandWriter::Person, rid)
            .unwrap()
            .body["effect"]
            .clone()
    };
    assert_eq!(
        command(
            "t",
            "timer.set",
            serde_json::json!({"key":"poll","after_secs":10,"every_secs":60,"body":{"test":true}})
        )["state"],
        "ok"
    );
    assert_eq!(store.fire_mission_timers(19).unwrap(), 0);
    assert_eq!(store.fire_mission_timers(201).unwrap(), 1);
    assert_eq!(store.fire_mission_timers(201).unwrap(), 0);
    let child = command(
        "c",
        "mission.start",
        serde_json::json!({"name":"synthetic-child","kept":true}),
    );
    let child = child["result"]["mission"].as_str().unwrap();
    assert_ne!(child, id);
    assert_eq!(
        command(
            "n",
            "notify",
            serde_json::json!({"kind":"report","text":"Synthetic report","key":"test"})
        )["state"],
        "ok"
    );
    for (rid, additional) in [
        ("bad-need", serde_json::json!({"need":"question"})),
        ("bad-urgency", serde_json::json!({"urgency":false})),
        ("bad-key", serde_json::json!({"key":"two words"})),
        ("empty-segment", serde_json::json!({"key":"nested//key"})),
    ] {
        let mut args = serde_json::json!({"kind":"report","text":"fixture","key":rid});
        args.as_object_mut()
            .unwrap()
            .extend(additional.as_object().unwrap().clone());
        assert_eq!(command(rid, "notify", args)["reason"], "invalid", "{rid}");
    }
    let text = "é".repeat(500);
    let reported = command(
        "long",
        "notify",
        serde_json::json!({
            "kind":"problem", "text":text, "key":"long", "urgency":"active"
        }),
    );
    let report = store
        .notification(reported["result"]["notification"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(report.content.body.as_deref(), Some(text.as_str()));
    report.content.check().unwrap();
    assert_eq!(
        command(
            "u",
            "event.emit",
            serde_json::json!({"type":"user.completed","subject":"project/synthetic","data":{"success":true}})
        )["state"],
        "ok"
    );
    assert_eq!(
        command(
            "p",
            "event.emit",
            serde_json::json!({"type":"user.completed","subject":"project/synthetic","data":{"nested":{"prompt":"fixture only"}}})
        )["state"],
        "failed"
    );
    let inner = store.inner.lock().unwrap();
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM events WHERE source=?1 AND type='user.completed'",
                &[format!("mission/{id}").into()]
            )
            .unwrap()[0]
            .get_i64(0),
        1
    );
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM mission_mailbox WHERE kind='timer.fired' AND state='done'",
                &[]
            )
            .unwrap()[0]
            .get_i64(0),
        1
    );
}

#[test]
fn a_move_transfers_pending_entries_at_one_log_boundary_and_cancels_old_plans() {
    let directory = crate::mission_shadow::tests::Fixture::new();
    let path = directory.path();
    let store = VaporStore::open(&path, "fixture").unwrap();
    store.enable_mission_shadow("fixture").unwrap();
    store.enable_mission_effects().unwrap();
    let request =
        serde_json::from_value(serde_json::json!({"request_id":"parent","kept":true})).unwrap();
    let parent = store
        .create_actor_mission(CommandWriter::Person, &request, 1)
        .unwrap()
        .body["mission"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "fixture").unwrap();
    worker.enable_command_steps();
    let send = |id: &str, key: &str, command: &str, args: serde_json::Value| {
        let request = vapor_kernel::shapes::CommandRequest {
            request_id: key.into(),
            command: command.into(),
            args,
        };
        assert_eq!(
            store
                .admit_mission_command(id, CommandWriter::Person, &request, 10)
                .unwrap()
                .status,
            202
        );
        assert!(worker.step_one().unwrap());
        store
            .mission_request(id, CommandWriter::Person, key)
            .unwrap()
            .body["effect"]
            .clone()
    };
    let child = send(
        &parent,
        "descendant",
        "mission.start",
        serde_json::json!({"name":"nested","kept":true}),
    );
    let source = child["result"]["mission"].as_str().unwrap();
    while worker.step_one().unwrap() {}
    let start = send(
        source,
        "session",
        "session.start",
        serde_json::json!({"prompt":{"text":"synthetic"},"child":{"name":"agent"}}),
    );
    assert_eq!(start["state"], "planned");
    let effect = store.planned_mission_effects(5).unwrap().pop().unwrap();
    let record = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 11);
    assert!(
        store
            .record_mission_launch(&effect, &record, &LaunchPolicy::default(), 11)
            .unwrap()
    );
    let session = format!("session/{}", record.id);
    let before = send(
        source,
        "before",
        "session.prompt",
        serde_json::json!({"session":session,"text":"earlier"}),
    );
    assert_eq!(before["state"], "planned");
    {
        // A held entry from before the move and an armed supervision timer both follow this child.
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at,state)
                 VALUES(?1,'normal','synthetic/held','child.deadline','child','kernel',?2,'{}',10,10,'held')",
                &[source.into(), session.as_str().into()],
            )
            .unwrap();
        inner
            .conn
            .execute(
                "INSERT INTO mission_timers(owner,kind,key,due,body,subject) VALUES(?1,'supervision','deadline',12,'{}',?2)",
                &[source.into(), session.as_str().into()],
            )
            .unwrap();
    }
    let args = serde_json::json!({"child":session,"from":format!("mission/{source}")});
    let moved = send(&parent, "adopt", "mission.adopt", args.clone());
    assert_eq!(moved["state"], "ok", "{moved}");
    let old = store
        .mission_request(source, CommandWriter::Person, "before")
        .unwrap();
    assert_eq!(old.body["effect"]["reason"], "moved");
    while worker.route_batch().unwrap() != 0 {}
    while worker.step_one().unwrap() {}
    let stale = send(&parent, "again", "mission.adopt", args);
    assert_eq!(stale["reason"], "moved");
    let inner = store.inner.lock().unwrap();
    let stays = inner
        .conn
        .query(
            "SELECT mission,from_log_seq,to_log_seq FROM mission_child_stays WHERE child=?1 ORDER BY seq",
            &[session.as_str().into()],
        )
        .unwrap();
    assert_eq!(stays.len(), 2);
    assert_eq!(stays[0].get_string(0), source);
    assert_eq!(stays[1].get_string(0), parent);
    assert_eq!(stays[0].get_u64(2), stays[1].get_u64(1));
    for sql in [
        "SELECT mission FROM mission_mailbox WHERE key='synthetic/held'",
        "SELECT owner FROM mission_timers WHERE kind='supervision'",
    ] {
        assert_eq!(inner.conn.query(sql, &[]).unwrap()[0].get_string(0), parent);
    }
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM mission_mailbox WHERE kind IN ('child.joined','child.left')",
                &[]
            )
            .unwrap()[0]
            .get_i64(0),
        2
    );
}

#[test]
fn a_full_slot_waits_before_any_effect_and_uses_the_new_policy_on_retry() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "slot");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 1);
    let refused = LaunchPolicy {
        unattended: 0,
        ..LaunchPolicy::default()
    };
    assert!(
        !store
            .record_mission_launch(&effect, &task, &refused, 10)
            .unwrap()
    );
    assert!(
        !store
            .refuse_unstarted_launch(&effect, LaunchRefusal::Dispatch, 10)
            .unwrap()
    );
    assert!(store.planned_mission_effects_at(5, 10).unwrap().is_empty());
    assert_eq!(store.planned_mission_effects_at(5, 11).unwrap().len(), 1);
    let waiting = store
        .mission_request("root", CommandWriter::Person, "slot")
        .unwrap();
    assert_eq!(waiting.body["effect"]["state"], "planned");
    assert_eq!(waiting.body["effect"]["reason"], "waiting_slot");
    let stale = LaunchPolicy {
        global_head: Some("old".into()),
        ..LaunchPolicy::default()
    };
    assert!(
        !store
            .record_mission_launch(&effect, &task, &stale, 11)
            .unwrap()
    );
    assert!(
        !store
            .refuse_unstarted_launch(&effect, LaunchRefusal::Dispatch, 11)
            .unwrap()
    );
    assert!(store.get_task(&task.id).unwrap().is_none());
    assert!(
        store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 12)
            .unwrap()
    );
    let started = store
        .mission_request("root", CommandWriter::Person, "slot")
        .unwrap();
    assert_eq!(started.body["effect"]["state"], "started");
    assert!(started.body["effect"]["reason"].is_null());
}

#[test]
fn unknown_starts_block_renamed_starts_and_prompts_with_the_same_text() {
    let directory = crate::mission_shadow::tests::Fixture::new();
    let path = directory.path();
    let store = VaporStore::open(&path, "fixture").unwrap();
    store.enable_mission_shadow("fixture").unwrap();
    store.enable_mission_effects().unwrap();
    let effect = keyed_fixture(&store, "first");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 1);
    assert!(
        store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    assert_eq!(store.observe_mission_sessions(0, 122).unwrap(), 1);
    let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "fixture").unwrap();
    worker.enable_command_steps();
    for (rid, name, args) in [
        (
            "renamed",
            "session.start",
            serde_json::json!({"prompt":{"text":"synthetic"},"child":{"name":"alternate"}}),
        ),
        (
            "prompt",
            "session.prompt",
            serde_json::json!({"session":format!("session/{}",task.id),"text":"synthetic","when":"turn_end"}),
        ),
    ] {
        let req = vapor_kernel::shapes::CommandRequest {
            request_id: rid.into(),
            command: name.into(),
            args,
        };
        assert_eq!(
            store
                .admit_mission_command(&effect.mission, CommandWriter::Person, &req, 123)
                .unwrap()
                .status,
            202
        );
        while worker.step_one().unwrap() {}
        let answer = store
            .mission_request(&effect.mission, CommandWriter::Person, rid)
            .unwrap();
        assert_eq!(answer.body["effect"]["reason"], "unknown_pending");
    }
    assert!(
        store
            .planned_mission_effects_at(32, 999)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn misshapen_or_unimplemented_launch_options_do_not_create_a_mission_or_run() {
    use serde_json::json;
    let store = actor_fixture("fixture");
    for override_ in [
        json!({"child":{"template":"other"}}),
        json!({"child":{"name":"valid","deadline_secs":10}}),
        json!({"child":null}),
        json!({"child":3}),
        json!({"project":17}),
        json!({"project":"wrong"}),
        json!({"cwd":false}),
        json!({"cwd":"relative"}),
        json!({"unrecognized":true}),
        json!({"child":{"restart":"transient"}}),
        json!({"harness":false}),
        json!({"notify":"yes"}),
        json!({"permissions":["reviewed"]}),
        json!({"unrecognized":null}),
    ] {
        let mut args = json!({"prompt":{"text":"fixture"}});
        args.as_object_mut()
            .unwrap()
            .extend(override_.as_object().unwrap().clone());
        let create = serde_json::from_value(json!({"request_id":"case","start":args})).unwrap();
        let answer = store
            .create_actor_mission(CommandWriter::Person, &create, 1)
            .unwrap();
        assert_eq!(answer.status, 422, "{override_}");
    }
    assert!(
        store
            .planned_mission_effects_at(32, 100)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_restored_foreign_actor_cannot_queue_or_signal_local_wrappers() {
    let directory = crate::mission_shadow::tests::Fixture::new();
    let path = directory.path();
    let store = VaporStore::open(&path, "source").unwrap();
    store.enable_mission_shadow("source").unwrap();
    store.enable_mission_effects().unwrap();
    let start = keyed_fixture(&store, "launch");
    let mut task = crate::tests::sample_task(start.target.as_deref().unwrap(), "synthetic", 2);
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    assert!(
        store
            .record_mission_launch(&start, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    store.inbox_reader_put("wrapper", 2).unwrap();
    let mut worker = crate::mission_shadow::ShadowWorker::open(&path, "source").unwrap();
    worker.enable_command_steps();
    {
        let inner = store.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "UPDATE mission_children SET status='running' WHERE mission=?1",
                &[start.mission.as_str().into()],
            )
            .unwrap();
    }
    let session = format!("session/{}", task.id);
    for (rid, command, args) in [
        (
            "p",
            "session.prompt",
            serde_json::json!({"session":session,"text":"fixture"}),
        ),
        (
            "s",
            "session.stop",
            serde_json::json!({"session":session,"mode":"now"}),
        ),
    ] {
        let req = vapor_kernel::shapes::CommandRequest {
            request_id: rid.into(),
            command: command.into(),
            args,
        };
        assert_eq!(
            store
                .admit_mission_command(&start.mission, CommandWriter::Person, &req, 3)
                .unwrap()
                .status,
            202
        );
        while worker.step_one().unwrap() {}
    }
    let own = store.planned_mission_effects_at(32, 3).unwrap();
    assert_eq!(own.len(), 2);
    let restored = VaporStore::open(&path, "new-host").unwrap();
    restored.enable_mission_shadow("new-host").unwrap();
    restored.enable_mission_effects().unwrap();
    assert!(
        restored
            .planned_mission_effects_at(32, 3)
            .unwrap()
            .is_empty()
    );
    for action in &own {
        if action.command == "session.prompt@1" {
            assert!(!restored.start_mission_prompt(action, 4).unwrap());
        } else {
            assert!(!restored.begin_mission_stop(action, false, 4).unwrap());
        }
    }
    assert!(store.inbox(&task.id).unwrap().is_empty());
    assert_eq!(store.planned_mission_effects_at(32, 4).unwrap().len(), 2);
    // A foreign task may also arrive between selecting the local actor's work
    // and its durable callback. Membership alone cannot authorize the wrapper.
    store.inner.lock().unwrap().conn.execute(
        "UPDATE core_tasks SET record_json=json_set(record_json,'$.host_id','other') WHERE id=?1",
        &[task.id.as_str().into()],
    ).unwrap();
    for action in &own {
        if action.command == "session.prompt@1" {
            assert!(store.start_mission_prompt(action, 5).unwrap()); // refusal was journaled
        } else {
            assert!(!store.begin_mission_stop(action, false, 5).unwrap());
        }
    }
    assert!(store.inbox(&task.id).unwrap().is_empty());
    assert_eq!(store.observe_mission_sessions(0, 5).unwrap(), 0);
    let rows = store
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT state,reason FROM mission_effects WHERE step>1 ORDER BY step",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.get_string(0) == "failed" && row.get_string(1) == "moved")
    );
}

#[test]
fn size_pressure_removes_ended_history_before_live_or_uncertain_receipts() {
    let store = actor_fixture("fixture");
    let old = keyed_fixture(&store, "old");
    let live = keyed_fixture(&store, "live");
    assert!(
        store
            .refuse_unstarted_launch(&old, LaunchRefusal::Dispatch, 2)
            .unwrap()
    );
    assert!(store.prune_to_journal_limit(5, 1, &|| false).unwrap() > 0);
    let inner = store.inner.lock().unwrap();
    let rows = inner
        .conn
        .query("SELECT mission,state FROM mission_effects", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get_string(0), live.mission);
    assert_eq!(rows[0].get_string(1), "planned");
    assert_eq!(
        inner
            .conn
            .query(
                "SELECT count(*) FROM notifications WHERE key='mission/journal/size' AND state!='resolved'",
                &[]
            )
            .unwrap()[0]
            .get_i64(0),
        1
    );
}

#[test]
fn due_deferrals_are_retired_by_a_later_preflight_failure() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "waiting");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    assert!(
        !store
            .record_mission_launch(
                &effect,
                &task,
                &LaunchPolicy {
                    unattended: 0,
                    ..Default::default()
                },
                10
            )
            .unwrap()
    );
    assert!(
        !store
            .refuse_unstarted_launch(&effect, LaunchRefusal::Dispatch, 10)
            .unwrap()
    );
    assert!(
        store
            .refuse_unstarted_launch(&effect, LaunchRefusal::Dispatch, 11)
            .unwrap()
    );
    let receipt = store
        .mission_request("root", CommandWriter::Person, "waiting")
        .unwrap();
    assert_eq!(receipt.body["effect"]["state"], "failed");
    assert_eq!(receipt.body["effect"]["reason"], "dispatch");
}

#[test]
fn busy_turn_end_stops_leave_room_for_later_ready_work_and_one_observed_close() {
    let store = actor_fixture("fixture");
    let first = keyed_fixture(&store, "live");
    let mut task = crate::tests::sample_task(first.target.as_deref().unwrap(), "synthetic", 2);
    assert!(
        store
            .record_mission_launch(&first, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    {
        let inner = store.inner.lock().unwrap();
        for step in 2..=18_u64 {
            inner
                .conn
                .execute(
                    "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,grant_id,
                     source,issuer,subject,state,created,target,generation) VALUES(?1,?2,1,?3,0,'session.stop@1','outside',?4,'-',
                     'person','command','person',?5,'planned',?3,?5,1)",
                    &[
                        first.mission.as_str().into(),
                        format!("1:{step}.0").into(),
                        step.into(),
                        serde_json::json!({"mode":if step<18{"turn_end"}else{"now"}})
                            .to_string()
                            .into(),
                        task.id.as_str().into(),
                    ],
                )
                .unwrap();
        }
    }
    let work = store.planned_mission_effects_at(16, 40).unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].key, "1:18.0");
    assert!(store.begin_mission_stop(&work[0], false, 40).unwrap());
    assert!(store.claim_idle_stops(41).unwrap().is_empty());
    task.state = vapor_proto::TaskState::Idle;
    task.updated_at_secs = 42;
    store.upsert_task(&task).unwrap();
    assert_eq!(store.claim_idle_stops(42).unwrap(), [(task.id.clone(), 42)]);
    assert!(store.claim_idle_stops(43).unwrap().is_empty());
    assert_eq!(store.planned_mission_effects_at(16, 44).unwrap().len(), 16);
    task.state = vapor_proto::TaskState::Exited;
    task.updated_at_secs = 45;
    store.upsert_task(&task).unwrap();
    assert_eq!(store.observe_mission_sessions(0, 46).unwrap(), 1);
}

#[test]
fn tampering_with_a_version_owner_or_bytes_cannot_pass_launch_integrity() {
    use crate::definitions::{GLOBAL_OWNER, NewDefinitionVersion};
    let store = actor_fixture("fixture");
    let body = b"{\"synthetic\":1}";
    let owned = store
        .definition_append(&NewDefinitionVersion {
            owner: GLOBAL_OWNER,
            expected_revision: None,
            body,
            author: "person",
            author_session: None,
            cause: "person",
            reason: "test",
            diff: None,
            decision: None,
            created: 1,
        })
        .unwrap()
        .unwrap();
    assert!(matches!(
        store.mission_launch_definition(256).unwrap(),
        LaunchDefinition::Present { .. }
    ));
    let effect = keyed_fixture(&store, "tampered");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    let policy = LaunchPolicy {
        global_head: Some(owned.hash.clone()),
        verified_bytes: body.len(),
        ..Default::default()
    };
    {
        let guard = store.inner.lock().unwrap();
        guard
            .conn
            .execute(
                "UPDATE definitions SET body=?2 WHERE hash=?1",
                &[owned.hash.as_str().into(), b"changed".to_vec().into()],
            )
            .unwrap();
    }
    assert!(matches!(
        store.mission_launch_definition(256).unwrap(),
        LaunchDefinition::Invalid
    ));
    assert!(
        !store
            .record_mission_launch(&effect, &task, &policy, 2)
            .unwrap()
    );
    {
        let guard = store.inner.lock().unwrap();
        guard
            .conn
            .execute(
                "UPDATE definitions SET body=?2 WHERE hash=?1",
                &[owned.hash.as_str().into(), body.to_vec().into()],
            )
            .unwrap();
        guard
            .conn
            .execute(
                "UPDATE definition_heads SET revision=revision+1 WHERE owner=?1",
                &[GLOBAL_OWNER.into()],
            )
            .unwrap();
    }
    assert!(matches!(
        store.mission_launch_definition(256).unwrap(),
        LaunchDefinition::Invalid
    ));
    assert!(
        !store
            .record_mission_launch(&effect, &task, &policy, 3)
            .unwrap()
    );
    assert!(store.get_task(&task.id).unwrap().is_none());
}

#[test]
fn a_full_normal_lane_refuses_another_command_without_folding_or_recording_it() {
    let store = actor_fixture("fixture");
    let action = keyed_fixture(&store, "first");
    let req = |key: &str| vapor_kernel::shapes::CommandRequest {
        command: "state.set".into(),
        request_id: key.into(),
        args: serde_json::json!({"path":"/test","value":1}),
    };
    let first = store
        .admit_mission_command(&action.mission, CommandWriter::Person, &req("one"), 2)
        .unwrap();
    assert_eq!(first.status, 202);
    store.inner.lock().unwrap().conn.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<255)
         INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
         SELECT ?1,'normal','f'||i,'timer.fired','timer','kernel',?1,'{}',2,2 FROM n",
        &[action.mission.as_str().into()],
    ).unwrap();
    assert_eq!(
        store
            .admit_mission_command(&action.mission, CommandWriter::Person, &req("one"), 3)
            .unwrap()
            .body,
        first.body
    );
    let over = store
        .admit_mission_command(&action.mission, CommandWriter::Person, &req("over"), 3)
        .unwrap();
    assert_eq!(
        (over.status, over.body["reason"].as_str()),
        (429, Some("rate"))
    );
    assert_eq!(
        store
            .mission_request(&action.mission, CommandWriter::Person, "over")
            .unwrap()
            .status,
        404
    );
    store
        .inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE mission_mailbox SET state='done' WHERE mission=?1 AND key='f1'",
            &[action.mission.as_str().into()],
        )
        .unwrap();
    assert_eq!(
        store
            .admit_mission_command(&action.mission, CommandWriter::Person, &req("over"), 4)
            .unwrap()
            .status,
        202
    );
}

#[test]
fn a_zero_generation_stop_without_a_membership_never_authorizes_a_signal() {
    let store = actor_fixture("fixture");
    let start = keyed_fixture(&store, "launch");
    let task = crate::tests::sample_task(start.target.as_deref().unwrap(), "synthetic", 2);
    assert!(
        store
            .record_mission_launch(&start, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    {
        let inner = store.inner.lock().unwrap();
        inner.conn.execute(
            "INSERT INTO mission_effects(mission,key,claim,step,idx,command,class,args,args_digest,grant_id,source,issuer,subject,state,created,target,generation)
             VALUES(?1,'1:2.0',1,2,0,'session.stop@1','outside','{\"mode\":\"now\"}','fixture','person','command','person',?2,'planned',3,?2,0)",
            &[start.mission.as_str().into(),task.id.as_str().into()],
        ).unwrap();
        inner
            .conn
            .execute(
                "DELETE FROM mission_children WHERE mission=?1",
                &[start.mission.as_str().into()],
            )
            .unwrap();
    }
    let stop = store.planned_mission_effects(1).unwrap().pop().unwrap();
    assert!(!store.begin_mission_stop(&stop, false, 3).unwrap());
    let rows = store
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT state,reason FROM mission_effects WHERE mission=?1 AND key=?2",
            &[stop.mission.into(), stop.key.into()],
        )
        .unwrap();
    assert_eq!(
        (rows[0].get_string(0), rows[0].get_string(1)),
        ("failed".into(), "moved".into())
    );
}

#[test]
fn deleting_a_keyed_session_never_discards_its_uncertain_receipt_or_live_owner() {
    let store = actor_fixture("fixture");
    let effect = keyed_fixture(&store, "history");
    let task = crate::tests::sample_task(effect.target.as_deref().unwrap(), "synthetic", 2);
    assert!(
        store
            .record_mission_launch(&effect, &task, &LaunchPolicy::default(), 2)
            .unwrap()
    );
    assert_eq!(store.observe_mission_sessions(0, 123).unwrap(), 1);
    assert!(store.remove_task(&task.id, 124).unwrap());
    let receipt = store
        .mission_request("root", CommandWriter::Person, "history")
        .unwrap();
    assert_eq!(receipt.body["effect"]["state"], "unknown");
    let inner = store.inner.lock().unwrap();
    let owner = inner
        .conn
        .query(
            "SELECT status FROM mission_children WHERE mission=?1 AND child=?2",
            &[effect.mission.into(), format!("session/{}", task.id).into()],
        )
        .unwrap();
    assert_eq!(owner.len(), 1);
    assert_eq!(owner[0].get_string(0), "lost");
}
