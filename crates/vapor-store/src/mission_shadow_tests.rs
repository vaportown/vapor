// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::tests::sample_task;
use proptest::prelude::*;
use std::path::PathBuf;
use vapor_proto::HostId;

const HOST: &str = "aabbccddeeff0123";

pub(crate) struct Fixture(PathBuf);
impl Fixture {
    pub(crate) fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("vapor-mission-shadow-{}", mint_id(1).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    pub(crate) fn path(&self) -> PathBuf {
        self.0.join("vapor.db")
    }
    fn store(&self) -> VaporStore {
        VaporStore::open(&self.path(), HOST).unwrap()
    }
    fn worker(&self) -> ShadowWorker {
        ShadowWorker::open(&self.path(), HOST).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn count(conn: &SqliteConn, table: &str) -> u64 {
    conn.query(&format!("SELECT count(*) FROM {table}"), &[])
        .unwrap()[0]
        .get_u64(0)
}
fn member(conn: &SqliteConn, id: &str) -> (String, u64) {
    let r = conn
        .query(
            "SELECT mission,generation FROM mission_children
                WHERE child='session/'||?1",
            &[id.into()],
        )
        .unwrap();
    (r[0].get_string(0), r[0].get_u64(1))
}
fn drain(worker: &ShadowWorker) {
    while worker.route_batch().unwrap() > 0 {}
    while worker.step_one().unwrap() {}
}

#[test]
// spec[verify mission.record.legacy-untouched]
fn first_flush_is_atomic_and_shadow_never_changes_wire_records_or_events() {
    let file = Fixture::new();
    let db = file.store();
    let worker = file.worker();
    let task = sample_task("first", "synthetic", 100);
    let baseline = VaporStore::open_in_memory(HOST).unwrap();
    baseline.upsert_task_fenced(&task, 0, 200).unwrap();
    assert!(!table_exists(&worker.conn, "mission_actors").unwrap());
    db.enable_mission_shadow(HOST).unwrap();
    worker
        .conn
        .exec_batch(
            "CREATE TRIGGER interrupt_stay BEFORE INSERT ON mission_child_stays BEGIN SELECT
        RAISE(ABORT,'interrupted'); END;",
        )
        .unwrap();
    assert!(db.upsert_task_fenced(&task, 0, 200).is_err());
    assert!(db.get_task("first").unwrap().is_none());
    for table in [
        "mission_actors",
        "mission_children",
        "mission_child_stays",
        "mission_mailbox",
        "_vapor_outbox",
    ] {
        assert_eq!(count(&worker.conn, table), 0, "{table}");
    }
    worker
        .conn
        .exec_batch("DROP TRIGGER interrupt_stay")
        .unwrap();
    db.upsert_task_fenced(&task, 0, 200).unwrap();
    assert_eq!(
        db.get_task("first").unwrap(),
        baseline.get_task("first").unwrap()
    );
    assert_eq!(
        db.pending_outbox_ops(20).unwrap(),
        baseline.pending_outbox_ops(20).unwrap()
    );
    drain(&worker);
    assert_eq!(count(&worker.conn, "events"), 0);
    assert_eq!(count(&worker.conn, "mission_steps"), 1);
    drop(db);
    let reopened = file.store();
    reopened
        .upsert_task(&sample_task("off", "again", 100))
        .unwrap();
    assert_eq!(count(&worker.conn, "mission_actors"), 1);
}

#[test]
// spec[verify mission.ephemeral.lifetime]
fn plan_repair_continuations_and_retention_are_local_and_idempotent() {
    let file = Fixture::new();
    let db = file.store();
    let worker = file.worker();
    let mut v1 = sample_task("old-pass", "test", 10);
    v1.facets
        .insert("vapor.mission".into(), json!({"mission_id":"missing"}));
    db.upsert_task(&v1).unwrap();
    let mut distant = sample_task("foreign", "test", 10);
    distant.host_id = Some(HostId("other-host".into()));
    db.upsert_task(&distant).unwrap();
    let mut ended = sample_task("ended", "test", 10);
    ended.state = TaskState::Exited;
    db.upsert_task(&ended).unwrap();
    let mut first = sample_task("first", "test", 12);
    first.state = TaskState::Failed;
    first
        .facets
        .insert(vapor_proto::LOST_FACET.into(), json!({"at":12}));
    db.upsert_task(&first).unwrap();
    let before = migration_plan(&file.path(), HOST).unwrap();
    assert_eq!(
        (before.sessions, before.v1_passes, before.to_create),
        (3, 1, 2)
    );
    assert_eq!(before.anomalies, ["old-pass"]);
    assert!(!table_exists(&worker.conn, "mission_actors").unwrap());
    db.enable_mission_shadow(HOST).unwrap();
    assert!(worker.repair_batch(0).unwrap().is_some());
    assert!(worker.repair_batch(0).unwrap().is_none());
    let (mission, generation) = member(&worker.conn, "first");
    assert_eq!(generation, 1);
    let mut next = sample_task("continued", "test", 18);
    next.facets
        .insert(vapor_proto::RESUME_FACET.into(), json!({"from":"first"}));
    db.upsert_task(&next).unwrap();
    assert_eq!(member(&worker.conn, "continued"), (mission.clone(), 2));
    assert!(worker.repair_batch(0).unwrap().is_none());
    assert_eq!(count(&worker.conn, "mission_child_stays"), 3);
    let ended_status = worker
        .conn
        .query(
            "SELECT status,outcome FROM mission_actors a JOIN mission_child_stays s
        ON s.mission=a.id WHERE s.child='session/ended'",
            &[],
        )
        .unwrap();
    assert_eq!(
        (ended_status[0].get_string(0), ended_status[0].get_string(1)),
        ("ended".into(), "finished".into())
    );
    db.remove_task("first", 20).unwrap();
    assert_eq!(member(&worker.conn, "continued"), (mission, 2));
    db.remove_task("continued", 21).unwrap();
    assert_eq!(count(&worker.conn, "mission_actors"), 1);
    assert_eq!(migration_plan(&file.path(), HOST).unwrap().to_create, 0);
}

fn event(conn: &SqliteConn, kind: &str, data: serde_json::Value) {
    conn.execute(
        "INSERT INTO events(source,type,class,time,received,host,subject,session,trust,data)
        VALUES('vapord',?1,'state',1000,1000,?2,'session/a','a','host',?3)",
        &[kind.into(), HOST.into(), data.to_string().into()],
    )
    .unwrap();
}

#[test]
fn a_restart_replays_admitted_entries_and_separates_repeated_pause_transitions() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    let worker = file.worker();
    db.upsert_task(&sample_task("a", "synthetic", 1)).unwrap();
    for (kind, data) in [
        ("session.started", json!({})),
        ("session.activity.changed", json!({"needs_you":"question"})),
        ("session.activity.changed", json!({"needs_you":null})),
        (
            "session.activity.changed",
            json!({"needs_you":"permission"}),
        ),
        ("session.ended", json!({"exit_code":0})),
    ] {
        event(&worker.conn, kind, data);
    }
    while worker.route_batch().unwrap() > 0 {}
    drop(worker);
    let worker = file.worker();
    drain(&worker);
    assert_eq!(count(&worker.conn, "mission_steps"), 6);
    assert_eq!(count(&worker.conn, "events"), 5);
    let steps = worker
        .conn
        .query(
            "SELECT step,entry_key,claim FROM mission_steps ORDER BY step",
            &[],
        )
        .unwrap();
    assert_eq!(steps[2].get_string(1), "child/main/paused/log/2");
    assert_eq!(steps[4].get_string(1), "child/main/paused/log/4");
    for (i, row) in steps.iter().enumerate() {
        assert_eq!(row.get_u64(0), i as u64 + 1);
        assert_eq!(row.get_u64(2), 1);
    }
    assert_eq!(
        worker
            .conn
            .query("SELECT status FROM mission_actors", &[])
            .unwrap()[0]
            .get_string(0),
        "ended"
    );
    worker
        .conn
        .execute(
            "UPDATE event_cursors SET seq=0 WHERE consumer='kernel'",
            &[],
        )
        .unwrap();
    drain(&worker);
    assert_eq!(count(&worker.conn, "mission_steps"), 6);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]
    #[test]
    // spec[verify mission.child.one-parent]
    fn each_session_has_one_parent_across_retries_removal_and_restarts(
        ops in prop::collection::vec((0u8..4, 0u8..5), 1..20)
    ) {
        let file = Fixture::new();
        let mut db = file.store();
        db.enable_mission_shadow(HOST).unwrap();
        let worker = file.worker();
        for (record, operation) in ops {
            let id = format!("record-{record}");
            match operation {
                0 => db.upsert_task(&sample_task(&id, "fixture", 10)).unwrap(),
                1 => {
                    let mut task = sample_task(&id, "fixture", 10);
                    task.state = TaskState::Exited;
                    db.upsert_task(&task).unwrap();
                }
                2 => { db.remove_task(&id, 11).unwrap(); }
                3 => {
                    drop(db);
                    db = file.store();
                    db.enable_mission_shadow(HOST).unwrap();
                }
                _ => { worker.repair_batch(0).unwrap(); }
            }
            let missions = count(&worker.conn, "mission_actors");
            prop_assert_eq!(missions, count(&worker.conn, "mission_children"));
            prop_assert_eq!(missions, count(&worker.conn, "mission_child_stays"));
            prop_assert_eq!(missions, db.list_tasks().unwrap().len() as u64);
        }
    }
}

#[test]
fn restarting_repair_skips_settled_pages_and_preserves_the_last_root() {
    let fixture = Fixture::new();
    let db = fixture.store();
    let worker = fixture.worker();
    let mut task = sample_task("s1", "first page", 2);
    task.host_id = Some(HostId(HOST.to_owned()));
    task.project.clear();
    worker
        .conn
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<500)
         INSERT INTO core_tasks(id,record_json,hlc,updated_at_secs)
         SELECT 's'||i,json_set(?1,'$.id','s'||i),'0',2 FROM n",
            &[serde_json::to_string(&task).unwrap().into()],
        )
        .unwrap();
    let title = "🪂".repeat(120);
    let mut last = sample_task("last", &format!("{title} extra"), 91);
    last.created_at_secs = 73;
    last.project = "the 'other' project".to_owned();
    last.state = TaskState::Exited;
    last.pid = Some(u32::MAX);
    db.upsert_task(&last).unwrap();
    db.enable_mission_shadow(HOST).unwrap();
    assert!(worker.repair_batch(0).unwrap().is_some());
    assert_eq!(count(&worker.conn, "mission_child_stays"), 500);
    let first = worker
        .conn
        .query(
            "SELECT count(*) FROM mission_actors a JOIN mission_children c ON c.mission=a.id
         WHERE a.project IS NULL AND a.outcome IS NULL AND c.pid IS NULL",
            &[],
        )
        .unwrap();
    assert_eq!(first[0].get_u64(0), 500);
    // A settled root needs only a membership and deletion check. Invalid
    // metadata there must not block a later repair or be silently rewritten.
    worker
        .conn
        .execute("UPDATE core_tasks SET facets_json='{' WHERE id='s1'", &[])
        .unwrap();
    // Restart at zero with a partial page. Don't reuse any of the 500 staged roots.
    assert!(worker.repair_batch(0).unwrap().is_some());
    assert!(fixture.worker().repair_batch(0).unwrap().is_none());
    assert_eq!(count(&worker.conn, "mission_actors"), 501);
    assert_eq!(
        worker
            .conn
            .query("SELECT facets_json FROM core_tasks WHERE id='s1'", &[],)
            .unwrap()[0]
            .get_string(0),
        "{"
    );
    let rows = worker
        .conn
        .query(
            "SELECT a.title,a.title_source,a.project,a.created,a.updated,a.ended_at,a.outcome,
         c.status,c.pid,a.origin_host,b.ready=b.seq FROM mission_actors a
         JOIN mission_children c ON c.mission=a.id JOIN mission_mailbox b ON b.mission=a.id
         WHERE c.child='session/last'",
            &[],
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].0,
        vec![
            SqlVal::Text(title),
            "auto".into(),
            last.project.into(),
            73_i64.into(),
            91_i64.into(),
            91_i64.into(),
            "finished".into(),
            "exited".into(),
            i64::from(u32::MAX).into(),
            HOST.into(),
            1_i64.into(),
        ]
    );
}

/// Measure the startup repair on an indexed prior-format database. Preparing the
/// released-shaped records and checking their resulting memberships are outside the timer.
#[test]
#[cfg(not(debug_assertions))]
fn repair_ten_thousand_existing_sessions() {
    let fixture = Fixture::new();
    let db = fixture.store();
    let worker = fixture.worker();
    let mut task = sample_task("s1", "synthetic session", 1);
    task.host_id = Some(HostId(HOST.to_owned()));
    let record = serde_json::to_string(&task).unwrap();
    worker
        .conn
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1
        FROM n WHERE i<10000) INSERT INTO core_tasks(id,record_json,hlc,updated_at_secs) SELECT
        's'||i,json_set(?1,'$.id','s'||i),'0',1 FROM n",
            &[record.into()],
        )
        .unwrap();
    assert_eq!(
        migration_plan(&fixture.path(), HOST).unwrap().to_create,
        10000
    );
    db.enable_mission_shadow(HOST).unwrap();
    let start = std::time::Instant::now();
    let mut cursor = 0;
    while let Some(next) = worker.repair_batch(cursor).unwrap() {
        cursor = next;
    }
    let elapsed = start.elapsed();
    assert_eq!(count(&worker.conn, "mission_child_stays"), 10000);
    check_metric("mission_backfill_10000_ms", elapsed.as_secs_f64() * 1000.0);
}

#[test]
fn a_changed_snapshot_and_an_interrupted_step_leave_the_entry_pending() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    db.upsert_task(&sample_task("a", "test", 1)).unwrap();
    let worker = file.worker();
    let prepared = PendingStep::oldest(&worker.conn, false, HOST)
        .unwrap()
        .unwrap();
    worker
        .conn
        .execute("UPDATE mission_actors SET revision=revision+1", &[])
        .unwrap();
    assert!(!worker.conn.with_tx(|conn| prepared.commit(conn)).unwrap());
    assert_eq!(count(&worker.conn, "mission_steps"), 0);
    worker.conn.exec_batch("CREATE TRIGGER interrupt_commit BEFORE INSERT ON mission_steps BEGIN SELECT RAISE(ABORT,
        'interrupted'); END;").unwrap();
    assert!(worker.step_one().is_err());
    let row = worker
        .conn
        .query(
            "SELECT a.revision,a.step,b.state FROM mission_actors a
        JOIN mission_mailbox b ON b.mission=a.id",
            &[],
        )
        .unwrap();
    assert_eq!(
        (row[0].get_u64(0), row[0].get_u64(1), row[0].get_string(2)),
        (1, 0, "pending".into())
    );
    worker
        .conn
        .exec_batch("DROP TRIGGER interrupt_commit")
        .unwrap();
    assert!(file.worker().step_one().unwrap());
    assert!(!file.worker().step_one().unwrap());
    assert_eq!(count(&worker.conn, "mission_steps"), 1);
}

#[cfg(not(debug_assertions))]
fn check_metric(name: &str, measured: f64) {
    let budgets: serde_json::Value =
        serde_json::from_str(include_str!("../../../budgets.json")).unwrap();
    let limit = budgets["budgets"][name]["max"].as_f64().unwrap();
    println!("PERF_METRIC {name}={measured:.2}");
    assert!(measured <= limit, "{name} {measured:.2} exceeds {limit:.2}");
}

/// Measures the work shadow actually performs. Producing a full group of events on
/// a second handle also captures writer contention independently of route time.
#[cfg(not(debug_assertions))]
#[test]
fn shadow_route_delivery_and_steps_at_scale() {
    use std::sync::Barrier;
    use std::time::Instant;
    fn percentile(mut samples: Vec<f64>) -> f64 {
        samples.sort_by(f64::total_cmp);
        samples[samples.len() * 95 / 100]
    }
    fn run() -> [f64; 4] {
        let file = Fixture::new();
        let store = file.store();
        store.enable_mission_shadow(HOST).unwrap();
        let worker = file.worker();
        for i in 0..200 {
            store
                .upsert_task(&sample_task(&format!("s{i}"), "synthetic", 0))
                .unwrap();
        }
        drain(&worker);
        let emit = |conn: &SqliteConn, i: u64, kind: &str, needs: bool| {
            let id = format!("s{}", i % 200);
            conn.execute_cached("INSERT INTO events(source,type,class,time,received,host,subject,session,trust,data)
                VALUES('vapord',?1,'state',?2,?2,?3,?4,?5,'host',?6)",
                &[kind.into(),i.into(),HOST.into(),format!("session/{id}").into(),id.into(),
                  json!({"needs_you": if needs{Some("question")}else{None}}).to_string().into()]).unwrap();
        };
        // A fact with no matching child work still advances the log cursor.
        for i in 0..2000 {
            emit(&worker.conn, i, "session.updated", false);
        }
        let mut routes = Vec::new();
        loop {
            let start = Instant::now();
            let count = worker.route_batch().unwrap();
            if count == 0 {
                break;
            }
            routes.push(start.elapsed().as_secs_f64() * 1e6 / count as f64);
        }
        let mut deliveries = Vec::new();
        let mut steps = Vec::new();
        for i in 0..2000 {
            emit(
                &worker.conn,
                i,
                "session.activity.changed",
                (i / 200) % 2 == 0,
            );
        }
        loop {
            let start = Instant::now();
            let count = worker.route_batch().unwrap();
            if count == 0 {
                break;
            }
            deliveries.push(start.elapsed().as_secs_f64() * 1e6 / count as f64);
        }
        loop {
            let start = Instant::now();
            if !worker.step_one().unwrap() {
                break;
            }
            steps.push(start.elapsed().as_secs_f64() * 1e6);
        }
        assert_eq!(steps.len(), 2000);
        // Start the appender and reader together. The reader uses a separate connection
        // and runs to the producer's final durable event, exercising actual WAL contention.
        let start = Barrier::new(2);
        let done = std::sync::atomic::AtomicBool::new(false);
        let writes = std::thread::scope(|scope| {
            let other = file.worker();
            let start_ref = &start;
            let done_ref = &done;
            let reader = scope.spawn(move || {
                start_ref.wait();
                loop {
                    let n = other.route_batch().unwrap();
                    let step = other.step_one().unwrap();
                    if n == 0 && !step {
                        if done_ref.load(std::sync::atomic::Ordering::Acquire) {
                            break;
                        }
                        std::thread::yield_now();
                    }
                }
            });
            start.wait();
            let mut samples = Vec::new();
            for i in 0..2000 {
                let begin = Instant::now();
                emit(
                    &worker.conn,
                    i,
                    "session.activity.changed",
                    (i / 200) % 2 == 0,
                );
                samples.push(begin.elapsed().as_secs_f64() * 1e6);
            }
            done.store(true, std::sync::atomic::Ordering::Release);
            reader.join().unwrap();
            samples
        });
        [
            percentile(routes),
            percentile(deliveries),
            percentile(steps),
            percentile(writes),
        ]
    }
    let mut fastest = [f64::INFINITY; 4];
    for _ in 0..3 {
        for (best, reading) in fastest.iter_mut().zip(run()) {
            *best = best.min(reading);
        }
    }
    for (metric, reading) in [
        "mission_route_us_p95",
        "mission_deliver_us_p95",
        "mission_step_us_p95",
        "event_append_contended_us_p95",
    ]
    .into_iter()
    .zip(fastest)
    {
        check_metric(metric, reading);
    }
}

#[test]
fn a_continuation_advances_past_history_and_late_events_keep_the_old_generation() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    let worker = file.worker();
    db.upsert_task(&sample_task("a", "first", 1)).unwrap();
    let (mission, _) = member(&worker.conn, "a");
    for generation in 1..=3 {
        let key = format!("child/main/started/g{generation}");
        worker.conn.execute("INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at,state)
             VALUES(?1,'normal',?2,'child.started','child','kernel','session/a','{}',1,1,'done')",&[mission.as_str().into(),key.into()]).unwrap();
    }
    let mut next = sample_task("b", "next", 2);
    next.facets
        .insert(vapor_proto::RESUME_FACET.into(), json!({"from":"a"}));
    db.upsert_task(&next).unwrap();
    assert_eq!(member(&worker.conn, "b"), (mission.clone(), 4));
    event(&worker.conn, "session.ended", json!({"exit_code":0}));
    drain(&worker);
    let row=worker.conn.query("SELECT c.child,c.status,a.status FROM mission_actors a JOIN mission_children c ON c.mission=a.id WHERE a.id=?1",&[mission.into()]).unwrap();
    assert_eq!(
        (
            row[0].get_string(0),
            row[0].get_string(1),
            row[0].get_string(2)
        ),
        ("session/b".into(), "running".into(), "active".into())
    );
    assert_eq!(
        worker
            .conn
            .query(
                "SELECT generation FROM mission_child_stays WHERE child='session/a'",
                &[]
            )
            .unwrap()[0]
            .get_u64(0),
        1
    );
    assert!(
        worker
            .conn
            .query(
                "SELECT 1 FROM mission_steps WHERE entry_key='child/main/exited/g1'",
                &[]
            )
            .unwrap()
            .len()
            == 1
    );
}

#[test]
fn invalid_entry_retries_then_pauses_only_its_mission() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    for id in ["broken", "healthy"] {
        db.upsert_task(&sample_task(id, "synthetic", 1)).unwrap();
    }
    let worker = file.worker();
    let (mission, _) = member(&worker.conn, "broken");
    worker
        .conn
        .execute(
            "UPDATE mission_mailbox SET body='invalid' WHERE mission=?1",
            &[mission.as_str().into()],
        )
        .unwrap();
    drain(&worker);
    let journal = worker
        .conn
        .query(
            "SELECT count(*),count(step),min(outcome) FROM mission_step_aborts WHERE mission=?1",
            &[mission.as_str().into()],
        )
        .unwrap();
    assert_eq!(
        (
            journal[0].get_u64(0),
            journal[0].get_u64(1),
            journal[0].get_string(2)
        ),
        (3, 0, "aborted".into())
    );
    let entry = worker.conn.query("SELECT a.status,b.state,b.reason,a.step FROM mission_actors a JOIN mission_mailbox b ON b.mission=a.id WHERE a.id=?1", &[mission.into()]).unwrap();
    assert_eq!(
        (
            entry[0].get_string(0),
            entry[0].get_string(1),
            entry[0].get_string(2),
            entry[0].get_u64(3)
        ),
        ("paused".into(), "dropped".into(), "step_failed".into(), 0)
    );
    assert_eq!(count(&worker.conn, "mission_steps"), 1);
}

#[test]
fn a_lost_session_is_uncertain_until_its_own_terminal_report() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    let mut task = sample_task("a", "synthetic", 1);
    db.upsert_task(&task).unwrap();
    task.state = TaskState::Failed;
    task.updated_at_secs += 1;
    task.facets
        .insert(vapor_proto::LOST_FACET.into(), json!({"at":2}));
    db.upsert_task(&task).unwrap();
    let worker = file.worker();
    for _ in 0..2 {
        event(&worker.conn, "session.updated", json!({"state":"failed"}));
    }
    drain(&worker);
    let child = worker
        .conn
        .query("SELECT status FROM mission_children", &[])
        .unwrap();
    assert_eq!(child[0].get_string(0), "lost");
    let actor = worker
        .conn
        .query("SELECT status FROM mission_actors", &[])
        .unwrap();
    assert_eq!(actor[0].get_string(0), "active");
    assert_eq!(count(&worker.conn, "mission_steps"), 2);
    event(&worker.conn, "session.ended", json!({"exit_code":0}));
    drain(&worker);
    let actor = worker
        .conn
        .query("SELECT status FROM mission_actors", &[])
        .unwrap();
    assert_eq!(actor[0].get_string(0), "ended");
}

#[test]
fn reenabling_shadow_retires_tombstoned_memberships() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    db.upsert_task(&sample_task("removed", "synthetic", 1))
        .unwrap();
    drop(db);
    let db = file.store();
    db.remove_task("removed", 12).unwrap();
    let worker = file.worker();
    assert_eq!(count(&worker.conn, "mission_actors"), 1);
    db.enable_mission_shadow(HOST).unwrap();
    let mut cursor = 0;
    while let Some(next) = worker.repair_batch(cursor).unwrap() {
        cursor = next;
    }
    assert_eq!(count(&worker.conn, "mission_actors"), 0);
}

#[test]
fn a_new_continuation_adopts_unrepaired_ancestors_in_reverse_insertion_order() {
    let file = Fixture::new();
    let db = file.store();
    let continuation = |id: &str, predecessor: &str, at| {
        let mut task = sample_task(id, "synthetic", at);
        task.facets.insert(
            vapor_proto::RESUME_FACET.into(),
            json!({"from":predecessor}),
        );
        task
    };
    db.upsert_task(&continuation("branch", "original", 2))
        .unwrap();
    db.upsert_task(&sample_task("original", "synthetic", 1))
        .unwrap();
    db.enable_mission_shadow(HOST).unwrap();
    db.upsert_task(&continuation("current", "branch", 3))
        .unwrap();
    let worker = file.worker();
    let (mission, generation) = member(&worker.conn, "current");
    assert_eq!(generation, 3);
    assert!(worker.repair_batch(0).unwrap().is_none());
    let stays = worker
        .conn
        .query(
            "SELECT child,generation FROM mission_child_stays WHERE mission=?1 ORDER BY generation",
            &[mission.into()],
        )
        .unwrap();
    let history = stays
        .iter()
        .map(|r| (r.get_string(0), r.get_u64(1)))
        .collect::<Vec<_>>();
    assert_eq!(
        history,
        [
            ("session/original".into(), 1),
            ("session/branch".into(), 2),
            ("session/current".into(), 3)
        ]
    );
    db.remove_task("current", 4).unwrap();
    let removed = worker
        .conn
        .query(
            "SELECT status,pid,generation FROM mission_children WHERE child='session/current'",
            &[],
        )
        .unwrap();
    assert_eq!(
        (
            removed[0].get_string(0),
            removed[0].get_opt_string(1),
            removed[0].get_u64(2)
        ),
        ("lost".into(), None, 3)
    );
    db.upsert_task(&continuation("again", "original", 5))
        .unwrap();
    assert_eq!(member(&worker.conn, "again").1, 4);
    db.remove_task("again", 6).unwrap();
    assert_eq!(count(&worker.conn, "mission_actors"), 1);
    db.remove_task("original", 5).unwrap();
    db.remove_task("branch", 6).unwrap();
    assert_eq!(count(&worker.conn, "mission_actors"), 0);
}

#[test]
fn an_unreadable_facet_does_not_block_repair_of_other_sessions() {
    let file = Fixture::new();
    let db = file.store();
    for id in ["a", "b"] {
        db.upsert_task(&sample_task(id, "synthetic", 9)).unwrap();
    }
    let worker = file.worker();
    worker
        .conn
        .execute("UPDATE core_tasks SET facets_json='{' WHERE id='a'", &[])
        .unwrap();
    db.enable_mission_shadow(HOST).unwrap();
    assert!(worker.repair_batch(0).unwrap().is_some());
    assert!(worker.repair_batch(0).unwrap().is_none());
    assert_eq!(count(&worker.conn, "mission_child_stays"), 1);
    assert_eq!(member(&worker.conn, "b").1, 1);
    let plan = migration_plan(&file.path(), HOST).unwrap();
    assert_eq!(plan.anomalies, ["a"]);
    assert_eq!(plan.with_stay, 1);
    worker
        .conn
        .execute("UPDATE core_tasks SET facets_json='{}' WHERE id='a'", &[])
        .unwrap();
    assert!(worker.repair_batch(0).unwrap().is_some());
    assert_eq!(count(&worker.conn, "mission_child_stays"), 2);
}

#[test]
fn an_unreadable_facet_cannot_infer_a_lost_or_exited_child_or_hold_up_later_events() {
    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    db.upsert_task(&sample_task("a", "synthetic", 7)).unwrap();
    let worker = file.worker();
    for bad in ["{", "[]", "null"] {
        worker.conn.execute(
            "UPDATE core_tasks SET record_json=json_set(record_json,'$.state','failed'),facets_json=?1 WHERE id='a'",
            &[bad.into()],
        ).unwrap();
        event(&worker.conn, "session.updated", json!({"state":"failed"}));
        event(&worker.conn, "session.ended", json!({"exit_code":null}));
        drain(&worker);
        assert_eq!(
            worker
                .conn
                .query("SELECT status FROM mission_children", &[])
                .unwrap()[0]
                .get_string(0),
            "running",
            "damaged facet bag {bad}"
        );
    }
    event(&worker.conn, "session.ended", json!({"exit_code":0}));
    drain(&worker);
    assert_eq!(
        worker
            .conn
            .query("SELECT outcome FROM mission_actors", &[])
            .unwrap()[0]
            .get_string(0),
        "finished"
    );
}

#[test]
fn a_bad_record_or_event_does_not_hide_valid_later_work() {
    let file = Fixture::new();
    let db = file.store();
    for name in ["odd", "a"] {
        db.upsert_task(&sample_task(name, "synthetic", 1)).unwrap();
    }
    let worker = file.worker();
    worker
        .conn
        .execute(
            "UPDATE core_tasks SET record_json=json_set(record_json,'$.state','future_state') WHERE id='odd'",
            &[],
        )
        .unwrap();
    db.enable_mission_shadow(HOST).unwrap();
    let mut cursor = 0;
    while let Some(next) = worker.repair_batch(cursor).unwrap() {
        cursor = next;
    }
    assert_eq!(count(&worker.conn, "mission_actors"), 1);
    let plan = migration_plan(&file.path(), HOST).unwrap();
    assert_eq!(plan.anomalies, ["odd"]);
    event(&worker.conn, "session.started", json!({}));
    worker
        .conn
        .execute("UPDATE events SET data='invalid'", &[])
        .unwrap();
    event(&worker.conn, "session.ended", json!({"exit_code":null}));
    drain(&worker);
    assert_eq!(
        worker
            .conn
            .query("SELECT status FROM mission_children", &[])
            .unwrap()[0]
            .get_string(0),
        "running"
    );
    event(&worker.conn, "session.ended", json!({"exit_code":17}));
    drain(&worker);
    assert_eq!(
        worker
            .conn
            .query("SELECT outcome FROM mission_actors", &[])
            .unwrap()[0]
            .get_string(0),
        "failed"
    );
}

#[test]
fn interrupted_bulk_repair_commits_no_partial_membership_and_retries_cleanly() {
    let file = Fixture::new();
    let store = file.store();
    for id in ["a", "b", "c"] {
        store.upsert_task(&sample_task(id, "synthetic", 1)).unwrap();
    }
    store.enable_mission_shadow(HOST).unwrap();
    let worker = file.worker();
    worker
        .conn
        .exec_batch(
            "CREATE TRIGGER fail_bulk_stay BEFORE INSERT ON mission_child_stays
        WHEN NEW.child='session/b' BEGIN SELECT RAISE(ABORT,'synthetic interruption'); END",
        )
        .unwrap();
    assert!(worker.repair_batch(0).is_err());
    for table in [
        "mission_actors",
        "mission_children",
        "mission_child_stays",
        "mission_mailbox",
    ] {
        assert_eq!(count(&worker.conn, table), 0);
    }
    worker
        .conn
        .exec_batch("DROP TRIGGER fail_bulk_stay")
        .unwrap();
    worker.repair_batch(0).unwrap();
    for table in [
        "mission_actors",
        "mission_children",
        "mission_child_stays",
        "mission_mailbox",
    ] {
        assert_eq!(count(&worker.conn, table), 3);
    }
    assert!(worker.repair_batch(0).unwrap().is_none());
}

#[test]
fn downgraded_shadow_preserves_newer_commands_and_steps_only_its_builtin_entries() {
    let file = Fixture::new();
    let store = file.store();
    store.enable_mission_shadow(HOST).unwrap();
    store
        .upsert_task(&sample_task("first", "synthetic", 1))
        .unwrap();
    let worker = file.worker();
    let (mission, _) = member(&worker.conn, "first");
    worker.conn.execute("INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,last_at)
        VALUES(?1,'normal','req/future','command','command','person','session/first','{}',2,2)",
        &[mission.into()]).unwrap();
    store
        .upsert_task(&sample_task("later", "synthetic", 3))
        .unwrap();
    drain(&worker);
    assert_eq!(count(&worker.conn, "mission_steps"), 2);
    let rows = worker
        .conn
        .query(
            "SELECT state,attempts FROM mission_mailbox WHERE key='req/future'",
            &[],
        )
        .unwrap();
    assert_eq!(
        (rows[0].get_string(0), rows[0].get_u64(1)),
        ("pending".into(), 0)
    );
}

#[test]
fn deleting_the_last_session_from_an_upgraded_journal_preserves_its_live_receipt() {
    let file = Fixture::new();
    let store = file.store();
    store.enable_mission_shadow(HOST).unwrap();
    let worker = file.worker();
    store
        .upsert_task(&sample_task("child", "synthetic", 1))
        .unwrap();
    drain(&worker);
    let (mission, _) = member(&worker.conn, "child");
    worker
        .conn
        .exec_batch(
            "CREATE TABLE fixture_outcomes(mission TEXT,state TEXT);
         CREATE VIEW mission_history_holds AS
             SELECT mission FROM fixture_outcomes WHERE state='unknown';",
        )
        .unwrap();
    worker
        .conn
        .execute(
            "INSERT INTO fixture_outcomes VALUES(?1,'unknown')",
            &[mission.as_str().into()],
        )
        .unwrap();
    store.remove_task("child", 3).unwrap();
    assert_eq!(count(&worker.conn, "mission_child_stays"), 0);
    assert_eq!(count(&worker.conn, "mission_steps"), 1);
    let owner=worker.conn.query("SELECT c.status FROM mission_children c JOIN mission_actors a ON a.id=c.mission WHERE a.id=?1", &[mission.into()]).unwrap();
    assert_eq!(owner[0].get_string(0), "lost");
}

#[test]
// spec[verify mission.keep.no-copy]
fn keep_session_requires_the_same_current_stay_and_commits_only_with_its_receipt() {
    use crate::mission_effects::CommandWriter;
    use vapor_proto::session_approval::Subject;

    let file = Fixture::new();
    let db = file.store();
    let worker = file.worker();
    let mut task = sample_task("task", "synthetic", 10);
    task.host_id = Some(HostId(HOST.into()));
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    task.pid = Some(81);
    let subject = Subject {
        host_id: HOST.into(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: "wrapper".into(),
    };
    let keep = |subject: &Subject, pid| {
        db.keep_session_mission(CommandWriter::Person, "keep", subject, pid, 20)
    };
    assert_eq!(keep(&subject, task.pid).unwrap().status, 404);
    db.enable_mission_shadow(HOST).unwrap();
    db.upsert_task(&task).unwrap();
    drain(&worker);
    assert_eq!(keep(&subject, task.pid).unwrap().status, 404);
    db.enable_mission_effects().unwrap();
    let conn = &worker.conn;
    let original = member(conn, "task");
    assert_eq!(keep(&subject, None).unwrap().status, 409);
    assert_eq!(keep(&subject, Some(98)).unwrap().status, 409);
    for wrong in [
        Subject {
            task_id: "other".into(),
            ..subject.clone()
        },
        Subject {
            created_at_secs: 1,
            ..subject.clone()
        },
        Subject {
            session_id: "replacement".into(),
            ..subject.clone()
        },
    ] {
        assert_eq!(keep(&wrong, task.pid).unwrap().status, 409);
    }
    assert_eq!(
        keep(
            &Subject {
                host_id: "remote".into(),
                ..subject.clone()
            },
            task.pid
        )
        .unwrap()
        .status,
        404
    );
    for (change, restore) in [
        (
            "UPDATE mission_actors SET claim_state='lost'",
            "UPDATE mission_actors SET claim_state='held'",
        ),
        (
            "UPDATE mission_actors SET status='ended'",
            "UPDATE mission_actors SET status='active'",
        ),
        (
            "UPDATE mission_child_stays SET generation=2",
            "UPDATE mission_child_stays SET generation=1",
        ),
        (
            "UPDATE mission_child_stays SET joined_by='adopt'",
            "UPDATE mission_child_stays SET joined_by='launch'",
        ),
        (
            "UPDATE mission_child_stays SET to_log_seq=1",
            "UPDATE mission_child_stays SET to_log_seq=NULL",
        ),
        (
            "UPDATE core_tasks SET deleted=1",
            "UPDATE core_tasks SET deleted=0",
        ),
    ] {
        conn.exec_batch(change).unwrap();
        let before = db.pending_outbox_ops(20).unwrap();
        assert_eq!(keep(&subject, task.pid).unwrap().status, 409, "{change}");
        assert_eq!(db.pending_outbox_ops(20).unwrap(), before);
        conn.exec_batch(restore).unwrap();
    }
    // Deleting and restoring the fixture record each advance its sync sequence.
    let prior = db.pending_outbox_ops(20).unwrap();
    conn.exec_batch("CREATE TRIGGER abort_keep BEFORE INSERT ON mission_requests BEGIN SELECT RAISE(ABORT,'lost receipt'); END;").unwrap();
    assert!(keep(&subject, task.pid).is_err());
    conn.exec_batch("DROP TRIGGER abort_keep").unwrap();
    assert_eq!(count(conn, "mission_requests"), 0);
    assert_eq!(count(conn, "mission_steps"), 1);
    assert_eq!(count(conn, "mission_mailbox"), 1);
    assert_eq!(
        conn.query("SELECT kept FROM mission_actors", &[]).unwrap()[0].get_u64(0),
        0
    );
    let answer = keep(&subject, task.pid).unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body["mission"], original.0);
    assert_eq!(db.get_task("task").unwrap(), Some(task.clone()));
    assert_eq!(member(conn, "task"), original);
    assert_eq!(count(conn, "mission_child_stays"), 1);
    assert_eq!(count(conn, "mission_actors"), 1);
    assert_eq!(count(conn, "mission_steps"), 2);
    assert_eq!(count(conn, "mission_effects"), 0);
    assert_eq!(count(conn, "session_inbox"), 0);
    assert_eq!(db.pending_outbox_ops(20).unwrap(), prior);
    drop(db);

    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    db.enable_mission_effects().unwrap();
    assert_eq!(
        db.keep_session_mission(CommandWriter::Person, "keep", &subject, None, 30)
            .unwrap(),
        answer
    );
    assert_eq!(
        db.keep_session_mission(
            CommandWriter::Session("wrapper"),
            "keep",
            &subject,
            task.pid,
            30
        )
        .unwrap()
        .status,
        403
    );
    assert_eq!(
        db.keep_session_mission(CommandWriter::Person, "again", &subject, task.pid, 30)
            .unwrap()
            .status,
        409
    );
    assert_eq!(
        db.keep_session_mission(
            CommandWriter::Person,
            "keep",
            &Subject {
                session_id: "different".into(),
                ..subject
            },
            None,
            30
        )
        .unwrap()
        .body["reason"],
        "request_reused"
    );
    assert_eq!(count(conn, "mission_steps"), 2);
    assert_eq!(count(conn, "mission_requests"), 1);
}

#[test]
// spec[verify mission.domain.prompt-into]
fn kept_mission_pages_and_prompt_admission_use_the_same_host_and_revision() {
    use crate::mission_effects::CommandWriter::{Person, Session};
    use vapor_proto::missions::local::{KeptPage, PAGE_SIZE, Prompt, Queued};

    let file = Fixture::new();
    let db = file.store();
    db.enable_mission_shadow(HOST).unwrap();
    db.enable_mission_effects().unwrap();
    let worker = file.worker();
    let conn = &worker.conn;
    let mut task = sample_task("task", "Title", 10);
    task.host_id = Some(HostId(HOST.into()));
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    db.upsert_task(&task).unwrap();
    drain(&worker);
    let (id, _) = member(conn, "task");
    let page = |after: Option<&str>| -> KeptPage {
        let answer = db.kept_missions(Person, HOST, after).unwrap();
        assert_eq!(answer.status, 200);
        serde_json::from_value(answer.body).unwrap()
    };
    let mut prompt = Prompt {
        request_id: "first".into(),
        host_id: HOST.into(),
        expected_revision: 1,
        prompt: "Compare the samples".into(),
    };
    let post = |body: &Prompt| db.prompt_kept_mission(&id, Person, body, 12).unwrap();
    assert_eq!(post(&prompt).status, 409);
    assert!(page(None).missions.is_empty());
    assert_eq!(
        db.kept_missions(Person, HOST, Some("root")).unwrap().status,
        422
    );
    assert_eq!(
        db.kept_missions(Person, "elsewhere", None).unwrap().status,
        404
    );
    assert_eq!(
        db.kept_missions(Session("task"), HOST, None)
            .unwrap()
            .status,
        403
    );
    conn.exec_batch("UPDATE mission_actors SET kept=1,revision=7")
        .unwrap();
    let first = page(None);
    assert_eq!(first.host_id, HOST);
    assert_eq!(first.next, None);
    let [row] = first.missions.as_slice() else {
        panic!("one kept Mission");
    };
    assert_eq!(row.id, id);
    assert_eq!(row.title, task.title);
    assert_eq!(row.project.as_ref(), Some(&task.project));
    assert_eq!(row.revision, 7);
    assert_eq!(row.subject.as_ref().unwrap().session_id, "wrapper");
    assert!(row.can_prompt);
    assert_eq!(post(&prompt).status, 409);
    prompt.expected_revision = row.revision;
    assert_eq!(
        post(&Prompt {
            host_id: "another-host".into(),
            ..prompt.clone()
        })
        .status,
        404
    );
    for invalid in [
        "  ".to_string(),
        "\0".to_string(),
        "é".repeat(4097),
        "\u{1}".repeat(3000),
    ] {
        assert_eq!(
            post(&Prompt {
                prompt: invalid,
                ..prompt.clone()
            })
            .status,
            422
        );
    }
    for change in ["status='paused'", "status='ended'", "claim_state='lost'"] {
        conn.exec_batch(&format!("UPDATE mission_actors SET {change}"))
            .unwrap();
        assert!(!page(None).missions[0].can_prompt);
        assert_eq!(post(&prompt).status, 409);
        conn.exec_batch("UPDATE mission_actors SET status='active',claim_state='held'")
            .unwrap();
    }
    conn.exec_batch("UPDATE mission_child_stays SET generation=4")
        .unwrap();
    assert!(page(None).missions[0].subject.is_none());
    conn.exec_batch("UPDATE mission_child_stays SET generation=1;
        INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,role)
        SELECT id,'extra','session/other','session','adopted',1,'starting','other' FROM mission_actors;").unwrap();
    assert!(page(None).missions[0].subject.is_none());
    assert_eq!(count(conn, "mission_requests"), 0);
    let admitted = post(&prompt);
    assert_eq!(admitted.status, 202);
    let queued: Queued = serde_json::from_value(admitted.body.clone()).unwrap();
    assert_eq!(queued.mission, id);
    assert_eq!(queued.entry, "req/first");
    assert_eq!(queued.state, "queued");
    assert_eq!(
        db.prompt_kept_mission(&id, Session("task"), &prompt, 20)
            .unwrap()
            .status,
        403
    );
    conn.exec_batch("UPDATE mission_actors SET revision=8,status='paused'")
        .unwrap();
    assert_eq!(post(&prompt), admitted);
    assert_eq!(
        post(&Prompt {
            expected_revision: 8,
            ..prompt.clone()
        })
        .body["reason"],
        "request_reused"
    );
    assert_eq!(
        post(&Prompt {
            prompt: "Changed".into(),
            ..prompt.clone()
        })
        .body["reason"],
        "request_reused"
    );
    assert_eq!(count(conn, "mission_requests"), 1);
    assert_eq!(count(conn, "mission_mailbox"), 2);

    for i in 0..PAGE_SIZE {
        let start = serde_json::from_value(json!({"request_id":format!("sample-{i}"),"kept":true}))
            .unwrap();
        assert_eq!(
            db.create_actor_mission(Person, &start, 40).unwrap().status,
            201
        );
    }
    let first = page(None);
    assert_eq!(first.missions.len(), PAGE_SIZE);
    assert_eq!(
        first.next.as_ref(),
        Some(&first.missions.last().unwrap().id)
    );
    let second = page(first.next.as_deref());
    assert_eq!(second.next, None);
    assert_eq!(second.missions.len(), 1);
    assert!(second.missions[0].id > first.next.unwrap());
}

#[test]
fn a_resumed_child_cannot_end_or_reopen_a_kept_mission() {
    for (before, child_state) in [
        ("active", TaskState::Exited),
        ("paused", TaskState::Working),
        ("ended", TaskState::Working),
    ] {
        let file = Fixture::new();
        let db = file.store();
        db.enable_mission_shadow(HOST).unwrap();
        let worker = file.worker();
        let conn = &worker.conn;
        db.upsert_task(&sample_task("initial", "Sample", 10))
            .unwrap();
        drain(&worker);
        let (id, generation) = member(conn, "initial");
        conn.execute(
            "UPDATE mission_actors SET kept=1,status=?1,revision=4,updated=24,
              outcome=CASE WHEN ?1='ended' THEN 'finished' END,
              ended_at=CASE WHEN ?1='ended' THEN 24 END",
            &[before.into()],
        )
        .unwrap();
        // A restored continuation can already have exited when first observed.
        let mut resumed = sample_task("continued", "Sample", 20);
        resumed.state = child_state;
        resumed
            .facets
            .insert(vapor_proto::RESUME_FACET.into(), json!({"from":"initial"}));
        db.upsert_task(&resumed).unwrap();
        assert_eq!(member(conn, "continued"), (id, generation + 1));
        let rows = conn
            .query(
                "SELECT revision,status,outcome,ended_at,updated FROM mission_actors",
                &[],
            )
            .unwrap();
        let [actor] = rows.as_slice() else {
            panic!("expected the original Mission");
        };
        assert_eq!(actor.get_u64(0), 5);
        assert_eq!(actor.text(1), before);
        assert_eq!(
            actor.get_opt_string(2).as_deref(),
            (before == "ended").then_some("finished")
        );
        assert_eq!(actor.get_u64(3), if before == "ended" { 24 } else { 0 });
        assert_eq!(actor.get_u64(4), 24);
    }
}
