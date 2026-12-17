// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-local, implicit mission membership. Every write here is inside the transaction
//! that owns its session record or the repair batch. These tables have no sync triggers.

use super::sqlite_ffi::{SqlVal, SqliteConn};
use super::{VaporStore, normalize_device_hex16};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use serde_json::json;
use vapor_kernel::{
    Config,
    ids::ChildName,
    mailbox::{ChildChange, Occurrence},
};
use vapor_proto::{TaskOrigin, TaskRecord, TaskState};

const SCHEMA: &str = include_str!("mission_shadow.sql");

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct ImplicitMissionPlan {
    pub sessions: u64,
    pub with_stay: u64,
    pub v1_passes: u64,
    pub to_create: u64,
    pub anomalies: Vec<String>,
}

impl VaporStore {
    /// Enables just the host-local shadow on this store handle. New stores start off.
    pub fn enable_mission_shadow(&self, host: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.conn.with_tx(|conn| conn.exec_batch(SCHEMA))?;
        inner.mission_shadow_host = Some(host.to_owned());
        Ok(())
    }
}

/// A ULID carries the launch time in its first 48 bits and 80 fresh random bits.
pub(super) fn mint_id(now_secs: u64) -> Result<String, String> {
    let mut bytes = [0; 16];
    bytes[..6].copy_from_slice(
        &now_secs
            .saturating_mul(1000)
            .min((1 << 48) - 1)
            .to_be_bytes()[2..],
    );
    SystemRandom::new()
        .fill(&mut bytes[6..])
        .map_err(|_| "the system random source failed")?;
    let value = u128::from_be_bytes(bytes);
    let digits = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut id = String::from("m_");
    for place in (0..26).rev() {
        id.push(char::from(digits[((value >> (place * 5)) & 31) as usize]));
    }
    Ok(id)
}

fn status(task: &TaskRecord) -> (&'static str, Option<&'static str>) {
    match task.state {
        TaskState::Exited => ("exited", Some("finished")),
        TaskState::Failed if task.facets.contains_key(vapor_proto::LOST_FACET) => ("lost", None),
        TaskState::Failed => ("exited", Some("failed")),
        TaskState::Launching => ("starting", None),
        TaskState::Waiting => ("paused", None),
        TaskState::Working | TaskState::Idle => ("running", None),
    }
}

fn local(task: &TaskRecord, host: &str) -> bool {
    task.host_id.as_ref().is_none_or(|owner| owner.0 == host)
}

/// A first flush and a repair use the same membership check. A retired record may
/// have only a stay, after a continuation replaced the current child reference.
// spec[impl mission.ephemeral.from-prompt]
// spec[impl mission.record.legacy-untouched]
// spec[impl mission.child.one-parent]
fn enroll(conn: &SqliteConn, host: &str, task: &TaskRecord, repair: bool) -> Result<(), String> {
    if !local(task, host) || task.facets.contains_key("vapor.mission") {
        return Ok(());
    }
    if previous(task).is_none() {
        return enroll_one(conn, host, task, repair);
    }
    // A first flush can beat startup repair, and restores need not preserve row order.
    // Materialize the predecessor chain from oldest to newest in this same transaction.
    let mut chain = Vec::new();
    let mut parent = previous(task).map(str::to_owned);
    let mut visited = std::collections::HashSet::from([task.id.clone()]);
    let read_parent = format!(
        "SELECT t.record_json,t.facets_json FROM core_tasks t WHERE {OWN_LIVE}
         AND t.id=?3 AND NOT EXISTS (
           SELECT 1 FROM mission_child_stays WHERE child='session/'||t.id)"
    );
    let host_id = normalize_device_hex16(host);
    while let Some(id) = parent {
        if !visited.insert(id.clone()) {
            // A cycle has no accountable first launch. Preserve its records for inspection.
            return Ok(());
        }
        let rows = conn.query_cached(
            &read_parent,
            &[host.into(), host_id.as_str().into(), id.into()],
        )?;
        let Some(row) = rows.first() else {
            break;
        };
        let (Ok(mut ancestor), Ok(facets)) = (row.json::<TaskRecord>(0), row.json(1)) else {
            return Ok(());
        };
        ancestor.facets = facets;
        if !local(&ancestor, host) || ancestor.facets.contains_key("vapor.mission") {
            break;
        }
        parent = previous(&ancestor).map(str::to_owned);
        chain.push(ancestor);
    }
    for ancestor in chain.iter().rev() {
        enroll_one(conn, host, ancestor, true)?;
    }
    enroll_one(conn, host, task, repair)
}

fn previous(task: &TaskRecord) -> Option<&str> {
    task.facets
        .get(vapor_proto::RESUME_FACET)?
        .get("from")?
        .as_str()
}

fn enroll_one(
    conn: &SqliteConn,
    host: &str,
    task: &TaskRecord,
    repair: bool,
) -> Result<(), String> {
    if !local(task, host) || task.facets.contains_key("vapor.mission") {
        return Ok(());
    }
    let child = format!("session/{}", task.id);
    if !conn
        .query_cached(
            "SELECT 1 FROM mission_child_stays WHERE child=?1
        UNION ALL SELECT 1 FROM mission_children WHERE child=?1 LIMIT 1",
            &[child.as_str().into()],
        )?
        .is_empty()
    {
        return Ok(());
    }
    let (child_status, outcome) = status(task);
    let at = task.created_at_secs;
    if let Some(previous) = previous(task) {
        let parent = format!("session/{previous}");
        if let Some(row) = conn
            .query_cached(
                "SELECT c.mission,c.name,c.generation,c.child FROM mission_child_stays s
                  JOIN mission_children c ON c.mission=s.mission AND c.name=s.name
                  WHERE s.child=?1 AND s.to_log_seq IS NULL",
                &[parent.as_str().into()],
            )?
            .first()
        {
            let mission = row.get_string(0);
            let name = row.get_string(1);
            let generation = next_generation(conn, &mission, &name, row.get_u64(2))?;
            conn.execute_cached(
                "UPDATE mission_children SET child=?2,generation=?6,status=?3,exit_reason=?4,pid=?5
                  WHERE child=?1",
                &[
                    row.get_string(3).into(),
                    child.as_str().into(),
                    child_status.into(),
                    outcome.map(str::to_owned).into(),
                    task.pid.map_or(SqlVal::Null, |p| i64::from(p).into()),
                    generation.into(),
                ],
            )?;
            // Only a temporary Mission follows the lifetime of its session.
            // A resumed child cannot undo a person's pause or end a kept Mission.
            conn.execute_cached(
                "UPDATE mission_actors SET revision=revision+1,
                    status=CASE WHEN kept=0 THEN ?2 ELSE status END,
                    outcome=CASE WHEN kept=0 THEN ?3 ELSE outcome END,
                    ended_at=CASE WHEN kept=0 THEN ?4 ELSE ended_at END,
                    updated=CASE WHEN kept=0 THEN ?5 ELSE max(updated,?5) END
                 WHERE id=?1",
                &[
                    mission.as_str().into(),
                    if outcome.is_some() { "ended" } else { "active" }.into(),
                    outcome.map(str::to_owned).into(),
                    outcome.map_or(SqlVal::Null, |_| task.updated_at_secs.into()),
                    task.updated_at_secs.into(),
                ],
            )?;
            return stay(conn, &child, &mission, &name, generation, at, "continue");
        }
    }
    let mission = mint_id(at)?;
    let (via, by) = if repair {
        ("repair", "rule")
    } else if task.facets.contains_key("vapor.trigger") {
        ("trigger", "rule")
    } else if task.origin == TaskOrigin::Terminal {
        ("terminal", "person")
    } else {
        ("prompt", "person")
    };
    let end = outcome.map_or(SqlVal::Null, |_| task.updated_at_secs.into());
    let title: String = task.title.chars().take(120).collect();
    conn.execute_cached(
        "INSERT INTO mission_actors(id,parent,status,outcome,definition_hash,prompt_ref,project,
        origin_host,created,updated,ended_at,title,title_source,origin)
        VALUES (?1,'root',?2,?3,'core/default.1',?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        &[
            mission.as_str().into(),
            if outcome.is_some() { "ended" } else { "active" }.into(),
            outcome.map(str::to_owned).into(),
            child.as_str().into(),
            (!task.project.is_empty())
                .then_some(task.project.clone())
                .into(),
            host.into(),
            at.into(),
            task.updated_at_secs.into(),
            end,
            title.into(),
            "auto".into(),
            json!({"via":via,"by":by}).to_string().into(),
        ],
    )?;
    conn.execute_cached(
        "INSERT INTO mission_children(mission,name,child,kind,rule,generation,status,exit_reason,
        pid,role) VALUES (?1,'main',?2,'session','adopted',1,?3,?4,?5,'main')",
        &[
            mission.as_str().into(),
            child.as_str().into(),
            child_status.into(),
            outcome.map(str::to_owned).into(),
            task.pid.map_or(SqlVal::Null, |p| i64::from(p).into()),
        ],
    )?;
    stay(
        conn,
        &child,
        &mission,
        "main",
        1,
        at,
        if repair { "repair" } else { "launch" },
    )?;
    conn.execute_cached(
        "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,subject,body,first_at,
        last_at) VALUES (?1,'normal','kernel/started','mission.started','kernel','kernel',?2,?3,
        ?4,?4)",
        &[
            mission.as_str().into(),
            format!("mission/{mission}").into(),
            json!({"adopted":child}).to_string().into(),
            at.into(),
        ],
    )?;
    conn.execute_cached(
        "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
        &[],
    )?;
    Ok(())
}

/// A restored or carried child can already have journaled generations above its row.
/// A new start must advance past every recorded generation to keep its entry keys unique.
fn next_generation(
    conn: &SqliteConn,
    mission: &str,
    name: &str,
    current: u64,
) -> Result<u64, String> {
    let rows = conn.query_cached(
        "SELECT max(g) FROM (
            SELECT generation AS g FROM mission_child_stays WHERE mission=?1 AND name=?2
            UNION ALL SELECT CAST(substr(key, length('child/'||?2||'/started/g')+1) AS INTEGER)
              FROM mission_mailbox WHERE mission=?1 AND key GLOB 'child/'||?2||'/started/g[0-9]*'
            UNION ALL SELECT CAST(json_extract(body,'$.generation') AS INTEGER) FROM mission_mailbox
              WHERE mission=?1 AND CASE WHEN json_valid(body) THEN json_extract(body,'$.name')=?2 ELSE 0 END)",
        &[mission.into(), name.into()],
    )?;
    let floor = rows.first().map_or(0, |row| row.get_u64(0)).max(current);
    if floor >= u64::from(u32::MAX) {
        return Err("logical child generation is exhausted".into());
    }
    Ok(floor + 1)
}

fn stay(
    conn: &SqliteConn,
    child: &str,
    mission: &str,
    name: &str,
    generation: u64,
    at: u64,
    by: &str,
) -> Result<(), String> {
    conn.execute_cached(
        "INSERT INTO mission_child_stays(child,mission,name,from_log_seq,generation,joined_at,joined_by)
        VALUES (?1,?2,?3,0,?6,?4,?5)",
        &[
            child.into(),
            mission.into(),
            name.into(),
            at.into(),
            by.into(),
            generation.into(),
        ],
    )?;
    Ok(())
}

pub(super) fn first_flush(conn: &SqliteConn, host: &str, task: &TaskRecord) -> Result<(), String> {
    enroll(conn, host, task, false)
}

/// Read a stable snapshot. A plan on an older store uses only its existing tables.
/// The read-only connection deliberately does not run the store's opening migrations.
pub fn migration_plan(path: &std::path::Path, host: &str) -> Result<ImplicitMissionPlan, String> {
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(ImplicitMissionPlan::default());
    }
    let path = path.canonicalize().map_err(|error| error.to_string())?;
    let sidecar = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let wal = sidecar("-wal");
    let journal = sidecar("-journal");
    let shm = sidecar("-shm");
    let exists = |p: &std::path::Path| p.try_exists().map_err(|e| e.to_string());
    let stamp = || -> Result<_, String> {
        let meta = path.metadata().map_err(|e| e.to_string())?;
        Ok((meta.len(), meta.modified().map_err(|e| e.to_string())?))
    };
    for _ in 0..3 {
        let before = stamp()?;
        if exists(&wal)? {
            // A live reader must see committed WAL frames and must open its index read-only.
            if !exists(&shm)? {
                return Err(
                    "the local database needs its WAL index recovered before planning".into(),
                );
            }
            return plan(&SqliteConn::open_read_only(&path, false)?, host);
        }
        if exists(&journal)? {
            return plan(&SqliteConn::open_read_only(&path, false)?, host);
        }
        // Ordinary SQLite opens even a closed WAL-mode database by creating two sidecars.
        // A checkpointed image has neither; discard the optimistic read if a writer returned.
        let result = plan(&SqliteConn::open_read_only(&path, true)?, host);
        if !exists(&wal)? && !exists(&journal)? && before == stamp()? {
            return result;
        }
    }
    Err("the local database changed during the plan; retry when its writer is quiet".into())
}

fn table_exists(conn: &SqliteConn, table: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
            &[table.into()],
        )?
        .is_empty())
}

fn plan(conn: &SqliteConn, host: &str) -> Result<ImplicitMissionPlan, String> {
    let tx = conn.read_snapshot()?;
    let mut plan = ImplicitMissionPlan::default();
    if !table_exists(conn, "core_tasks")? {
        return Ok(plan);
    }
    let membership = if table_exists(conn, "mission_child_stays")? {
        "EXISTS(SELECT 1 FROM mission_child_stays s WHERE s.child='session/'||t.id)"
    } else {
        "0"
    };
    let valid_mission = if table_exists(conn, "mission_records")? {
        "EXISTS(SELECT 1 FROM mission_records m WHERE m.id=json_extract(t.facets_json,
            '$.\"vapor.mission\".mission_id'))"
    } else {
        "0"
    };
    // Let the decoder below report a damaged row by id. A JSON function on
    // that row would otherwise abort the entire read-only plan.
    let sql = format!(
        "SELECT t.id,{membership},
            CASE WHEN json_valid(t.facets_json) THEN json_type(t.facets_json,'$.\"vapor.mission\"') IS NOT NULL END,
            CASE WHEN json_valid(t.facets_json) THEN {valid_mission} END,
            t.record_json,t.facets_json FROM core_tasks t WHERE {OWN_LIVE} ORDER BY t.id"
    );
    for row in conn.query(&sql, &[host.into(), normalize_device_hex16(host).into()])? {
        plan.sessions += 1;
        if row.json::<TaskRecord>(4).is_err()
            || row
                .json::<std::collections::BTreeMap<String, serde_json::Value>>(5)
                .is_err()
        {
            plan.anomalies.push(row.get_string(0));
        } else if row.get_i64(2) != 0 {
            plan.v1_passes += 1;
            if row.get_i64(3) == 0 {
                plan.anomalies.push(row.get_string(0));
            }
        } else if row.get_i64(1) != 0 {
            plan.with_stay += 1;
        } else {
            plan.to_create += 1;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(plan)
}

const OWN_LIVE: &str = "t.deleted=0 AND (json_extract(t.record_json,'$.host_id')=?1 OR
    (json_extract(t.record_json,'$.host_id') IS NULL
    AND substr(json_extract(t.field_hlcs_json,'$.id'),-16)=?2))";

/// A separate writer visits existing rows once, in rowid order. The first-flush hook
/// is already active on the daemon connection. No event producer holds this handle.
pub struct ShadowWorker {
    conn: SqliteConn,
    host: String,
    execute_commands: bool,
}

/// Stage a checked root directly. The temporary table stays private to the
/// worker and the durable inserts still run as a set after the whole page.
fn stage_root(conn: &SqliteConn, host: &str, task: TaskRecord) -> Result<(), String> {
    // Match SQLite's integer affinity for unsigned values outside its signed
    // range without wrapping a far-future timestamp into a negative one.
    fn timestamp(secs: u64) -> SqlVal {
        i64::try_from(secs).map_or_else(|_| secs.to_string().into(), SqlVal::Int)
    }

    let (status, outcome) = status(&task);
    conn.execute_cached(
        "INSERT INTO temp.shadow_first_stays
         (mission,child,status,outcome,project,host,created,updated,title,title_source,pid)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'auto',?10)",
        &[
            mint_id(task.created_at_secs)?.into(),
            format!("session/{}", task.id).into(),
            status.into(),
            outcome.map(str::to_owned).into(),
            (!task.project.is_empty()).then_some(task.project).into(),
            host.into(),
            timestamp(task.created_at_secs),
            timestamp(task.updated_at_secs),
            task.title.chars().take(120).collect::<String>().into(),
            task.pid.map_or(SqlVal::Null, |pid| i64::from(pid).into()),
        ],
    )?;
    Ok(())
}

impl ShadowWorker {
    pub fn open(path: &std::path::Path, host: &str) -> Result<Self, String> {
        let conn = SqliteConn::open_file(path)?;
        conn.exec_batch(
            "PRAGMA temp_store=MEMORY; CREATE TEMP TABLE shadow_first_stays(
            mission TEXT,child TEXT,status TEXT,outcome TEXT,project TEXT,host TEXT,
            created INTEGER,updated INTEGER,title TEXT,title_source TEXT,pid INTEGER)",
        )?;
        Ok(Self {
            conn,
            host: host.to_owned(),
            execute_commands: false,
        })
    }

    pub fn enable_command_steps(&mut self) {
        self.execute_commands = true;
    }

    /// Visits at most 500 rows, returning the last rowid for the next batch.
    pub fn repair_batch(&self, after: i64) -> Result<Option<i64>, String> {
        // A stay settles membership, even for an earlier conversation in a
        // continuation. Only a tombstone needs attention in that case. CASE
        // keeps SQLite from parsing each settled prompt to check its host.
        let eligible = format!(
            "(CASE WHEN EXISTS(SELECT 1 FROM mission_child_stays s WHERE s.child='session/'||t.id)
                   THEN t.deleted=1
                   WHEN {OWN_LIVE} AND json_valid(t.facets_json)
                   THEN json_type(t.facets_json,'$.\"vapor.mission\"') IS NULL
                     AND NOT EXISTS(SELECT 1 FROM mission_children c WHERE c.child='session/'||t.id)
                   ELSE 0 END)"
        );
        let host_id = normalize_device_hex16(&self.host);
        let scan = format!(
            "SELECT t.rowid FROM core_tasks t NOT INDEXED WHERE t.rowid>?3 AND {eligible}
                            ORDER BY t.rowid LIMIT 500"
        );
        // Anti-joining a large already-repaired database must not hold the writer lock.
        let candidates = self.conn.query_cached(
            &scan,
            &[
                self.host.as_str().into(),
                host_id.as_str().into(),
                after.into(),
            ],
        )?;
        if candidates.is_empty() {
            return Ok(None);
        }
        // Drive the join from the short id page. Starting at the deleted-state index
        // would scan all live records afresh for every small transaction.
        let read = format!(
            "SELECT t.record_json,t.facets_json,t.deleted,t.id FROM json_each(?3) ids
             CROSS JOIN core_tasks t ON t.rowid=ids.value WHERE {eligible} ORDER BY t.rowid"
        );
        // Consume this 500-id page once. Re-reading the first 500 eligible records
        // after every short write repeatedly checks records that are already in this page.
        let ids: Vec<_> = candidates.iter().map(|r| r.get_i64(0)).collect();
        let page = serde_json::to_string(&ids).map_err(|err| err.to_string())?;
        self.conn.with_tx(|conn| {
            let mut staged = false;
            let mut continuations = Vec::new();
            let rows = conn.query_cached(
                &read,
                &[
                    self.host.as_str().into(),
                    host_id.as_str().into(),
                    page.into(),
                ],
            )?;
            for row in rows {
                if row.get_i64(2) == 1 {
                    remove_record(conn, &row.get_string(3))?;
                    continue;
                }
                let (Ok(mut task), Ok(facets)) = (row.json::<TaskRecord>(0), row.json(1)) else {
                    continue;
                };
                task.facets = facets;
                if previous(&task).is_some() {
                    continuations.push(task);
                } else {
                    if !staged {
                        conn.execute_cached("DELETE FROM temp.shadow_first_stays", &[])?;
                        staged = true;
                    }
                    stage_root(conn, &self.host, task)?;
                }
            }
            if staged {
                conn.exec_batch(include_str!("mission_shadow_repair.sql"))?;
            }
            for task in continuations {
                enroll(conn, &self.host, &task, true)?;
            }
            Ok(())
        })?;
        Ok(ids.last().copied())
    }
}

/// The last local record keeps an ephemeral actor alive. A removed predecessor must
/// leave its continuation's child and open stay intact.
// spec[impl mission.ephemeral.lifetime]
pub(super) fn remove_record(conn: &SqliteConn, id: &str) -> Result<(), String> {
    let child = format!("session/{id}");
    let args = [child.as_str().into()];
    let parents = conn.query_cached(
        "SELECT DISTINCT mission FROM mission_child_stays WHERE child=?1",
        &args,
    )?;
    conn.execute_cached("DELETE FROM mission_child_stays WHERE child=?1", &args)?;
    // Its latest record may be removed while an earlier conversation record is retained.
    // Keep the last address and generation for continuation, without claiming a live wrapper.
    conn.execute_cached(
        "UPDATE mission_children SET status='lost',pid=NULL,exit_reason=NULL
                         WHERE child=?1 AND status!='exited'",
        &args,
    )?;
    // A newer journal can retain this actor across a downgrade. It owns its
    // retention rules; shadow only needs the mission identifiers it still uses.
    let has_holds = !conn
        .query_cached(
            "SELECT 1 FROM sqlite_master WHERE type='view' AND name='mission_history_holds'",
            &[],
        )?
        .is_empty();
    for row in parents {
        let mission = [row.get_string(0).into()];
        if has_holds
            && !conn
                .query_cached(
                    "SELECT 1 FROM mission_history_holds WHERE mission=?1 LIMIT 1",
                    &mission,
                )?
                .is_empty()
        {
            continue;
        }
        conn.execute_cached(
            "DELETE FROM mission_children WHERE child=?1 AND mission=?2 AND NOT EXISTS(SELECT 1
             FROM mission_child_stays s WHERE s.mission=mission_children.mission AND s.name=mission_children.name)",
            &[child.as_str().into(), row.get_string(0).into()],
        )?;
        if !conn
            .query_cached(
                "SELECT 1 FROM mission_actors WHERE id=?1 AND kept=0
            AND NOT EXISTS(SELECT 1 FROM mission_child_stays
            WHERE mission=?1)",
                &mission,
            )?
            .is_empty()
        {
            for table in [
                "mission_steps",
                "mission_step_aborts",
                "mission_mailbox",
                "mission_children",
            ] {
                conn.execute_cached(&format!("DELETE FROM {table} WHERE mission=?1"), &mission)?;
            }
            conn.execute_cached("DELETE FROM mission_actors WHERE id=?1", &mission)?;
        }
    }
    Ok(())
}

impl ShadowWorker {
    /// A cursor and its deliveries advance together, even after a replay. The next
    /// transaction steps pending entries. A crash between the two loses no work.
    pub fn route_batch(&self) -> Result<usize, String> {
        let start = std::time::Instant::now();
        self.conn.with_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT seq,type,subject,data,time,host,source,trust FROM events
                WHERE seq>coalesce((SELECT seq FROM event_cursors
                WHERE consumer='kernel'),0) ORDER BY seq LIMIT 16",
                &[],
            )?;
            let mut count = 0;
            let mut last = None;
            for row in rows {
                let seq = row.get_u64(0);
                let at = row.get_u64(4) / 1000;
                if self.execute_commands && row.get_string(5) == self.host {
                    super::mission_effects::summary_policy::wake(
                        conn,
                        &self.host,
                        &row.get_string(1),
                        &row.get_string(2),
                        &row.get_string(7),
                        seq,
                        at,
                    )?;
                }
                if self.execute_commands
                    && row.get_string(5) == self.host
                    && row.get_string(1) == "mission.moved"
                    && row.get_string(7) == "internal"
                {
                    super::mission_effects::adopt::route_move(
                        conn,
                        seq,
                        &row.get_string(2),
                        &row.get_string(3),
                        &row.get_string(6),
                        at,
                    )?;
                } else if row.get_string(5) == self.host {
                    route_child(
                        conn,
                        seq,
                        at,
                        &row.get_string(1),
                        &row.get_string(2),
                        &row.get_string(3),
                    )?;
                }
                count += 1;
                last = Some((seq, at));
                if start.elapsed() >= std::time::Duration::from_millis(2) {
                    break;
                }
            }
            if let Some((seq, at)) = last {
                conn.execute_cached(
                    "INSERT INTO event_cursors(consumer,seq,updated) VALUES('kernel',?1,?2)
                    ON CONFLICT(consumer) DO UPDATE SET seq=excluded.seq,updated=excluded.updated",
                    &[seq.into(), at.into()],
                )?;
            }
            Ok(count)
        })
    }

    /// Compute from a snapshot and commit only while its claim, revision and entry
    /// still match. After three races, prepare once under the write transaction.
    // spec[ref mission.step.atomic]
    pub fn step_one(&self) -> Result<bool, String> {
        for _ in 0..3 {
            let Some(step) = PendingStep::oldest(&self.conn, self.execute_commands, &self.host)?
            else {
                return Ok(false);
            };
            if self.conn.with_tx(|conn| step.commit(conn))? {
                return Ok(true);
            }
        }
        self.conn.with_tx(|conn| {
            match PendingStep::oldest(conn, self.execute_commands, &self.host)? {
                Some(step) => step.commit(conn),
                None => Ok(false),
            }
        })
    }
}

struct PendingStep {
    effects_enabled: bool,
    host: String,
    seq: u64,
    mission: String,
    kind: String,
    key: String,
    child: String,
    body: Option<serde_json::Value>,
    at: u64,
    claim: u64,
    number: u64,
    revision: u64,
    definition: String,
    count: u64,
    started: std::time::Instant,
}

impl PendingStep {
    fn oldest(
        conn: &SqliteConn,
        execute_commands: bool,
        host: &str,
    ) -> Result<Option<Self>, String> {
        let started = std::time::Instant::now();
        let rows = conn.query_cached(
            "SELECT b.seq,b.mission,b.kind,b.key,b.subject,b.body,b.last_at,a.claim,a.step,
                    a.revision,a.definition_hash,b.count
               FROM mission_mailbox b JOIN mission_actors a ON a.id=b.mission
              WHERE b.state='pending' AND a.status!='paused' AND a.claim_state='held' AND a.origin_host=?2
                AND ((b.source='kernel' AND b.kind='mission.started') OR
                     (b.source='child' AND b.kind IN ('child.started','child.lost','child.paused','child.resumed','child.exited'))
                     OR (?1=1 AND ((b.source='command' AND b.kind='command') OR b.source='effect' OR (b.source='child' AND b.kind IN ('child.left','child.joined')) OR (b.source='timer' AND b.kind='timer.fired'))))
              ORDER BY b.seq LIMIT 1",
            &[i64::from(execute_commands).into(),host.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        Ok(Some(Self {
            effects_enabled: execute_commands,
            host: host.to_owned(),
            seq: row.get_u64(0),
            mission: row.get_string(1),
            kind: row.get_string(2),
            key: row.get_string(3),
            child: row.get_string(4),
            body: row.json(5).ok(),
            at: row.get_u64(6),
            claim: row.get_u64(7),
            number: row.get_u64(8) + 1,
            revision: row.get_u64(9),
            definition: row.get_string(10),
            count: row.get_u64(11),
            started,
        }))
    }

    fn commit(&self, conn: &SqliteConn) -> Result<bool, String> {
        let tx_start = std::time::Instant::now();
        let Some(body) = self.body.as_ref().filter(|value| value.is_object()) else {
            return self.abort(conn, "invalid_entry");
        };
        let command =
            (self.kind == "command").then_some(crate::mission_effects::step::CommandStep {
                mission: &self.mission,
                entry: self.seq,
                claim: self.claim,
                step: self.number,
                at: self.at,
                body,
            });
        if let Some(step) = &command
            && !step.authorized(conn)?
        {
            return self.abort(conn, "invalid_arrival");
        }
        let changed = conn.execute_cached(
            "UPDATE mission_actors SET revision=revision+1,step=?2,updated=max(updated,?3)
              WHERE id=?1 AND claim=?4 AND revision=?5 AND claim_state='held' AND origin_host=?8
                AND EXISTS (SELECT 1 FROM mission_mailbox WHERE seq=?6 AND state='pending' AND count=?7)",
            &[self.mission.as_str().into(), self.number.into(), self.at.into(), self.claim.into(),
              self.revision.into(), self.seq.into(), self.count.into(),self.host.as_str().into()])?;
        if changed == 0 {
            return Ok(false);
        }
        if let Some(command) = command {
            command.apply(conn)?;
        }
        let status = match self.kind.as_str() {
            "child.started" | "child.resumed" => Some("running"),
            "child.paused" => Some("paused"),
            "child.exited" => Some("exited"),
            "child.lost" => Some("lost"),
            _ => None,
        };
        if let Some(status) = status {
            let reason = body["reason"].as_str().filter(|_| status == "exited");
            conn.execute_cached(
                "UPDATE mission_children SET status=?3,exit_reason=?4
                  WHERE mission=?1 AND child=?2 AND generation=?5 AND status!='exited'",
                &[
                    self.mission.as_str().into(),
                    self.child.as_str().into(),
                    status.into(),
                    reason.map(str::to_owned).into(),
                    body["generation"].as_u64().unwrap_or_default().into(),
                ],
            )?;
        }
        conn.execute_cached(
            "UPDATE mission_mailbox SET state='done',step=?2 WHERE seq=?1",
            &[self.seq.into(), self.number.into()],
        )?;
        let ended=conn.execute_cached(
            "UPDATE mission_actors SET status='ended',ended_at=?2,
                    outcome=(SELECT exit_reason FROM mission_children WHERE mission=?1 ORDER BY generation DESC LIMIT 1)
              WHERE id=?1 AND kept=0 AND status!='ended'
                AND EXISTS (SELECT 1 FROM mission_children WHERE mission=?1 AND status='exited')
                AND NOT EXISTS (SELECT 1 FROM mission_children WHERE mission=?1 AND status!='exited')
                AND NOT EXISTS (SELECT 1 FROM mission_mailbox WHERE mission=?1 AND kind LIKE 'child.%'
                                    AND state IN ('pending','held'))", &[self.mission.as_str().into(), self.at.into()])?;
        if self.effects_enabled {
            if self.kind == "mission.started" {
                super::mission_effects::local::lifecycle(
                    conn,
                    &self.mission,
                    "mission.started",
                    &format!("{}:{}/started", self.claim, self.number),
                    self.at,
                )?;
            }
            if ended > 0 {
                super::mission_effects::local::lifecycle(
                    conn,
                    &self.mission,
                    "mission.ended",
                    &format!("{}:{}/ended", self.claim, self.number),
                    self.at,
                )?;
            }
        }
        let micros = |start: std::time::Instant| {
            u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
        };
        conn.execute_cached(
            "INSERT INTO mission_steps(mission,claim,step,entry,entry_kind,entry_key,definition,
                    revision_before,revision_after,handler,outcome,took_us,tx_us,at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,(SELECT revision FROM mission_actors WHERE id=?1),'kernel','committed',?9,?10,?11)",
            &[
                self.mission.as_str().into(),
                self.claim.into(),
                self.number.into(),
                self.seq.into(),
                self.kind.as_str().into(),
                self.key.as_str().into(),
                self.definition.as_str().into(),
                self.revision.into(),
                micros(self.started).into(),
                micros(tx_start).into(),
                self.at.into(),
            ],
        )?;
        Ok(true)
    }
    fn abort(&self, conn: &SqliteConn, reason: &str) -> Result<bool, String> {
        let limit = i64::from(vapor_kernel::step::MAX_ATTEMPTS);
        let changed = conn.execute_cached(
            "UPDATE mission_mailbox SET attempts=attempts+1,
                  state=CASE WHEN attempts+1>=?2 THEN 'dropped' ELSE state END,
                  reason=CASE WHEN attempts+1>=?2 THEN 'step_failed' ELSE reason END
              WHERE seq=?1 AND state='pending' AND count=?3 AND EXISTS (
                    SELECT 1 FROM mission_actors WHERE id=?4 AND claim=?5 AND revision=?6)",
            &[
                self.seq.into(),
                limit.into(),
                self.count.into(),
                self.mission.as_str().into(),
                self.claim.into(),
                self.revision.into(),
            ],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        conn.execute_cached(
            "INSERT INTO mission_step_aborts(mission,claim,entry,entry_kind,entry_key,definition,
                    revision_before,revision_after,handler,outcome,reason,took_us,tx_us,at)
              VALUES (?1,?2,?3,?4,?5,?6,?7,?7,'kernel','aborted',?8,0,0,?9)",
            &[
                self.mission.as_str().into(),
                self.claim.into(),
                self.seq.into(),
                self.kind.as_str().into(),
                self.key.as_str().into(),
                self.definition.as_str().into(),
                self.revision.into(),
                reason.into(),
                self.at.into(),
            ],
        )?;
        conn.execute_cached(
            "UPDATE mission_actors SET status='paused',pause_reason='program_failed',revision=revision+1
              WHERE id=?1 AND status='active' AND EXISTS (SELECT 1 FROM mission_mailbox WHERE seq=?2 AND state='dropped')",
            &[self.mission.as_str().into(),self.seq.into()])?;
        Ok(true)
    }
}

fn route_child(
    conn: &SqliteConn,
    seq: u64,
    at: u64,
    event: &str,
    child: &str,
    data: &str,
) -> Result<(), String> {
    if !matches!(
        event,
        "session.started" | "session.activity.changed" | "session.ended" | "session.updated"
    ) {
        return Ok(());
    }
    let Ok(data) = serde_json::from_str::<serde_json::Value>(data) else {
        return Ok(());
    };
    if !data.is_object() {
        return Ok(());
    }
    // The event wakes reconciliation. Only the stored lost facet can mark a child lost.
    if event == "session.updated" &&
        (data["state"] != "failed" || conn.query_cached(
            "SELECT 1 FROM core_tasks WHERE id=?1 AND deleted=0 AND
             json_extract(record_json,'$.state')='failed' AND
             CASE WHEN json_valid(facets_json) THEN json_type(facets_json,'$.\"vapor.lost\"') IS NOT NULL END",
            &[child.strip_prefix("session/").unwrap_or("").into()])?.is_empty()) {
        return Ok(());
    }
    let row = conn.query_cached(
        "SELECT s.mission,s.name,s.generation,
                CASE WHEN c.child=s.child THEN c.status ELSE 'retired' END
           FROM mission_child_stays s JOIN mission_children c ON c.mission=s.mission AND c.name=s.name
          WHERE s.child=?1 AND s.from_log_seq<=?2 AND (s.to_log_seq IS NULL OR ?2<s.to_log_seq)
          ORDER BY s.seq DESC LIMIT 1",
        &[child.into(), seq.into()],
    )?;
    let Some(row) = row.first() else {
        return Ok(());
    };
    let mission = row.get_string(0);
    let generation = row.get_u64(2);
    let (change, reason) = match event {
        "session.updated" => ("lost", None),
        "session.started" => ("started", None),
        "session.ended" => {
            let Some(code) = data["exit_code"].as_i64() else {
                // A signal or missing exit status alone cannot prove a failure.
                // Only a readable facet map can establish that the lost marker is absent.
                let record = conn.query_cached(
                    "SELECT json_extract(record_json,'$.state'),json_type(facets_json,'$.\"vapor.lost\"')
                     FROM core_tasks WHERE id=?1 AND deleted=0 AND
                     CASE WHEN json_valid(facets_json) THEN json_type(facets_json)='object' END",
                    &[child.strip_prefix("session/").unwrap_or("").into()])?;
                let reason = record
                    .first()
                    .and_then(|row| match row.get_string(0).as_str() {
                        "exited" => Some("finished"),
                        "failed" if row.get_opt_string(1).is_none() => Some("failed"),
                        _ => None,
                    });
                if let Some(reason) = reason {
                    return admit_child(
                        conn,
                        seq,
                        at,
                        child,
                        row,
                        ChildChange::Exited {
                            generation: u32::try_from(generation)
                                .map_err(|_| "invalid child generation")?,
                        },
                        Some(reason),
                    );
                }
                return Ok(());
            };
            (
                "exited",
                Some(if code == 0 { "finished" } else { "failed" }),
            )
        }
        _ => {
            // Include previously routed but not yet stepped changes when deciding a transition.
            let previous = conn.query_cached(
                "SELECT kind FROM mission_mailbox WHERE mission=?1
                AND subject=?2 AND kind IN ('child.paused','child.resumed')
                ORDER BY seq DESC LIMIT 1",
                &[mission.as_str().into(), child.into()],
            )?;
            let paused = previous.first().map_or_else(
                || row.get_string(3) == "paused",
                |r| r.get_string(0) == "child.paused",
            );
            let needs = data["needs_you"].as_str();
            if paused == needs.is_some() {
                return Ok(());
            }
            if needs.is_some() {
                ("paused", needs)
            } else {
                ("resumed", None)
            }
        }
    };
    let generation = u32::try_from(generation).map_err(|_| "child generation is out of range")?;
    let change = match change {
        "started" => ChildChange::Started { generation },
        "lost" => ChildChange::Lost { generation },
        "exited" => ChildChange::Exited { generation },
        "paused" => ChildChange::Paused {
            log_seq: seq,
            generation,
        },
        _ => ChildChange::Resumed {
            log_seq: seq,
            generation,
        },
    };
    admit_child(conn, seq, at, child, row, change, reason)
}

fn admit_child(
    conn: &SqliteConn,
    seq: u64,
    at: u64,
    child: &str,
    membership: &super::sqlite_ffi::SqlRow,
    change: ChildChange,
    reason: Option<&str>,
) -> Result<(), String> {
    let mission = membership.get_string(0);
    let name = membership.get_string(1);
    let generation = membership.get_u64(2);
    let occurrence = Occurrence::Child {
        name: ChildName::parse(&name).map_err(|_| "invalid logical child name")?,
        change,
    };
    let key = occurrence.key(&Config::default());
    let kind = occurrence.kind();
    let body = json!({"child":child,"name":name,"generation":generation,"reason":reason});
    let inserted = conn.execute_cached(
        "INSERT INTO mission_mailbox(mission,lane,key,kind,source,issuer,log_seq,subject,body,
        first_at,last_at) VALUES(?1,'normal',?2,?3,'child','kernel',?4,?5,?6,?7,?7)
        ON CONFLICT(mission,key) DO NOTHING",
        &[
            mission.into(),
            key.into(),
            kind.into(),
            seq.into(),
            child.into(),
            body.to_string().into(),
            at.into(),
        ],
    )?;
    if inserted == 1 {
        conn.execute_cached(
            "UPDATE mission_mailbox SET ready=seq WHERE seq=last_insert_rowid()",
            &[],
        )?;
    }
    Ok(())
}

/// The persisted schema never opts a daemon into a new execution level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KernelLevel {
    Off,
    Shadow,
    On,
}

impl KernelLevel {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("shadow") => Self::Shadow,
            Some("on") => Self::On,
            _ => Self::Off,
        }
    }

    pub fn configured(home: &std::path::Path) -> Self {
        if let Some(level) = std::env::var_os("VAPOR_KERNEL") {
            return Self::parse(level.to_str());
        }
        let config = std::fs::read(home.join(".config/vapor/kernel.json"))
            .ok()
            .and_then(|contents| serde_json::from_slice::<serde_json::Value>(&contents).ok());
        Self::parse(config.as_ref().and_then(|value| value["kernel"].as_str()))
    }
}

pub fn configured(home: &std::path::Path) -> bool {
    KernelLevel::configured(home) != KernelLevel::Off
}

impl VaporStore {
    pub fn mission_shadow_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mission_shadow_host
            .is_some()
    }
}

#[cfg(test)]
#[path = "mission_shadow_tests.rs"]
pub(crate) mod tests;
