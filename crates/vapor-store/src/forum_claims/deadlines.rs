// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-owned timed claims. A replica can show the projected task. Only the
//! originating host commits transitions, recording each request in its own WAL.
use super::*;
use vapor_proto::forum_claim::{
    ClaimCommand, ClaimLookup, ClaimOperation, ClaimReceipt, ClaimView, authority, valid_key,
};

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn deadline(now: u64, seconds: u32) -> Result<u64, String> {
    if !(1..=86_400).contains(&seconds) {
        return Err("Use a claim duration between one second and one day".into());
    }
    now.checked_add(u64::from(seconds))
        .filter(|v| *v <= i64::MAX as u64)
        .ok_or_else(|| "Invalid claim deadline".into())
}

fn transition(
    command: &ClaimCommand,
    actor: &str,
    current: Option<ForumTask>,
    now: u64,
) -> Result<ForumTask, String> {
    use ClaimOperation::*;
    if current
        .as_ref()
        .is_some_and(|t| t.project != command.project)
    {
        return Err("Forum claim belongs to another project".into());
    }
    if current.as_ref().map_or(0, |t| t.fence) != command.expected_fence {
        return Err("Reload the current Forum claim fence".into());
    }
    if current.as_ref().is_some_and(|t| now < t.updated_at_secs) {
        return Err("The host clock precedes the last Forum claim transition".into());
    }
    // The snapshot projects a dependency set. Normalize it here, after hashing
    // the caller's request, so a released item accepts its displayed values.
    let mut operation = command.operation.clone();
    if let Claim {
        title,
        advisory_paths,
        depends_on,
        ..
    } = &mut operation
    {
        if !valid_text(title, 512)
            || advisory_paths.len() > 32
            || depends_on.len() > 32
            || advisory_paths.iter().any(|p| !valid_text(p, 256))
            || depends_on
                .iter()
                .any(|id| !valid_text(id, 192) || id == &command.work_item_id)
        {
            return Err("Supply a title and up to 32 valid advisory paths and dependencies".into());
        }
        depends_on.sort_unstable();
        depends_on.dedup();
    }
    let mut task = match (&operation, current) {
        (
            Claim {
                title,
                advisory_paths,
                depends_on,
                ..
            },
            None,
        ) => ForumTask {
            id: command.work_item_id.clone(),
            project: command.project.clone(),
            title: title.clone(),
            status: "ready".into(),
            assignee: None,
            fence: 0,
            advisory_paths: advisory_paths.clone(),
            depends_on: depends_on.clone(),
            updated_at_secs: now,
            expires_at_secs: None,
        },
        (_, Some(mut t)) => {
            t.depends_on.sort_unstable();
            t.depends_on.dedup();
            t
        }
        (_, None) => return Err("Create the Forum work item with a claim and fence zero".into()),
    };
    let held = active(&task);
    let expired = held && task.expires_at_secs.is_some_and(|end| now >= end);
    let owns = held && !expired && task.assignee.as_deref() == Some(actor);
    let (status, holder, until) = match &operation {
        Claim {
            title,
            advisory_paths,
            depends_on,
            lease_secs,
        } if task.status == "ready"
            && task.title == *title
            && task.advisory_paths == *advisory_paths
            && task.depends_on == *depends_on =>
        {
            (
                "claimed",
                Some(actor.to_owned()),
                Some(deadline(now, *lease_secs)?),
            )
        }
        Renew { lease_secs } if owns => {
            let end = deadline(now, *lease_secs)?;
            if task.expires_at_secs.is_none_or(|existing| end <= existing) {
                return Err("Renew to a later deadline".into());
            }
            ("claimed", Some(actor.to_owned()), Some(end))
        }
        TakeOver { lease_secs } if expired => (
            "claimed",
            Some(actor.to_owned()),
            Some(deadline(now, *lease_secs)?),
        ),
        Release {} if owns => ("ready", None, None),
        Expire {} if expired => ("ready", None, None),
        Complete {} if owns => ("done", None, None),
        _ => return Err("Reload the holder and deadline before changing this Forum claim".into()),
    };
    task.fence = task
        .fence
        .checked_add(1)
        .ok_or("Forum claim fence exhausted")?;
    task.status = status.into();
    task.assignee = holder;
    task.expires_at_secs = until;
    task.updated_at_secs = now;
    Ok(task)
}

// A notice is advisory. Limit the response, even in a large project, and mark a
// truncated list explicitly. Expired holders no longer reserve advisory paths.
fn advisory_conflicts(
    db: &SqliteConn,
    task: &ForumTask,
    now: u64,
) -> Result<(Vec<String>, bool), String> {
    if !active(task) || task.advisory_paths.is_empty() {
        return Ok((Vec::new(), false));
    }
    let paths = serde_json::to_string(&task.advisory_paths).map_err(|e| e.to_string())?;
    let rows = db.query_cached(
        &format!(
            "SELECT t.id FROM _vapor_forum_tasks t
         WHERE {ACTIVE_AT} AND t.project=?2 AND t.id!=?3
           AND EXISTS (SELECT 1 FROM json_each(t.advisory_paths_json) a, json_each(?4) b
             WHERE trim(trim(a.value),'/')!='' AND trim(trim(b.value),'/')!=''
             AND (instr(trim(trim(a.value),'/')||'/',trim(trim(b.value),'/')||'/')=1
               OR instr(trim(trim(b.value),'/')||'/',trim(trim(a.value),'/')||'/')=1))
         ORDER BY t.id LIMIT 33"
        ),
        &[
            now.into(),
            task.project.as_str().into(),
            task.id.as_str().into(),
            paths.into(),
        ],
    )?;
    let more = rows.len() > 32;
    Ok((
        rows.iter().take(32).map(|r| r.get_string(0)).collect(),
        more,
    ))
}

fn record_transition(
    db: &SqliteConn,
    host: &str,
    task: &ForumTask,
    before: Option<&str>,
    now: u64,
) -> Result<u64, String> {
    use vapor_events::{Append, Draft, Origin, Refs, Subject, Timestamp};
    let subject = Subject::new(vapor_events::map::POST, &task.id)?;
    let data = serde_json::json!({"post":subject.to_string(),"kind":"task","from_state":before,"to_state":task.status,"fence":task.fence});
    let encoded = serde_json::to_string(&data).map_err(|e| e.to_string())?;
    let draft = Draft {
        event_type: "forum.post.changed",
        subject,
        refs: Refs {
            project: Some(task.project.clone()),
            ..Default::default()
        },
        time: None,
        data,
    };
    let append = Append::built_in(
        draft,
        host,
        Origin::INTERNAL,
        Timestamp::from_millis(now.saturating_mul(1000)),
    )?;
    crate::events::insert(db, &append, &encoded)?
        .map(|event| event.seq)
        .ok_or_else(|| "Forum claim event was not recorded".into())
}

fn require_host(device: &str, host: &str, id: &str) -> Result<(), String> {
    if crate::normalize_device_hex16(host) != device || authority(id) != Some(device) {
        return Err("Send the Forum claim to the host that owns this work item".into());
    }
    Ok(())
}

fn require_pass(db: &SqliteConn, host: &str, run: &str, project: &str) -> Result<(), String> {
    let eligible = db.query_cached(
        "SELECT 1 FROM mission_runs r JOIN mission_records m ON m.id=r.mission_id AND m.host=r.host
         WHERE r.host=?1 AND r.id=?2 AND r.launch_claimed=1 AND r.settled=0 AND r.checkpoint IS NULL
           AND m.project=?3 AND json_extract(r.admission,'$.brief.project')=m.project
           AND json_extract(m.data,'$.mission.active_run_id')=r.id AND json_extract(m.data,'$.mission.status')='active'
           AND json_extract(m.data,'$.brief_generation')=r.brief_generation",
        &[host.into(), run.into(), project.into()],
    )?;
    if eligible.is_empty() {
        return Err("The current Mission pass cannot access this project's Forum claims".into());
    }
    Ok(())
}

impl VaporStore {
    /// Read one fence on its host. The local person or the current Mission
    /// pass can recover it even after the work item leaves the recent index.
    pub fn read_forum_claim(
        &self,
        host: &str,
        run: Option<&str>,
        lookup: &ClaimLookup,
        clock: impl FnOnce() -> u64,
    ) -> Result<ClaimView, String> {
        if !valid_text(&lookup.project, 256) {
            return Err("Supply the Forum work item's project".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        require_host(guard.clock.device_hex16(), host, &lookup.work_item_id)?;
        let db = &guard.conn;
        let _snapshot = db.read_snapshot()?;
        if let Some(id) = run {
            require_pass(db, host, id, &lookup.project)?;
        }
        let rows = db.query_cached(
            "SELECT fence, assignee, status, json_extract(envelope_json,'$.expires_at_secs')
             FROM _vapor_forum_tasks WHERE id=?1 AND project=?2 AND status!='unconfirmed'
               AND json_extract(envelope_json,'$.claim_protocol')='host-v1'",
            &[
                lookup.work_item_id.as_str().into(),
                lookup.project.as_str().into(),
            ],
        )?;
        let row = rows
            .first()
            .ok_or("No timed Forum claim for this work item in this project")?;
        let expires_at_secs = row.0[3].as_i64().and_then(|n| n.try_into().ok());
        let as_of_secs = clock();
        Ok(ClaimView {
            work_item_id: lookup.work_item_id.clone(),
            fence: row.get_i64(0),
            holder: row.get_opt_string(1),
            status: display_status(&row.get_string(2), expires_at_secs, as_of_secs).into(),
            expires_at_secs,
            as_of_secs,
        })
    }

    /// A claimed, active Mission pass may coordinate advisory work within its
    /// current project. It cannot authorize effects by acquiring a Forum claim.
    pub fn mission_forum_claim(
        &self,
        host: &str,
        run: &str,
        command: &ClaimCommand,
        clock: impl FnOnce() -> u64,
    ) -> Result<ClaimReceipt, String> {
        self.apply_forum_claim(host, run, command, clock, |db| {
            require_pass(db, host, run, &command.project)
        })
    }

    pub fn person_forum_claim(
        &self,
        host: &str,
        command: &ClaimCommand,
        clock: impl FnOnce() -> u64,
    ) -> Result<ClaimReceipt, String> {
        self.apply_forum_claim(host, "person", command, clock, |_| Ok(()))
    }

    #[cfg(test)]
    pub(super) fn forum_apply_claim(
        &self,
        actor: &str,
        command: &ClaimCommand,
        now: u64,
    ) -> Result<ClaimReceipt, String> {
        self.apply_forum_claim(&self.device_id(), actor, command, || now, |_| Ok(()))
    }

    fn apply_forum_claim(
        &self,
        host: &str,
        actor: &str,
        command: &ClaimCommand,
        clock: impl FnOnce() -> u64,
        check_actor: impl FnOnce(&SqliteConn) -> Result<(), String>,
    ) -> Result<ClaimReceipt, String> {
        if !valid_key(&command.request_id)
            || !valid_text(&command.project, 256)
            || !valid_text(actor, 256)
            || command.expected_fence < 0
        {
            return Err("Invalid Forum claim request, project, holder or fence".into());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        require_host(guard.clock.device_hex16(), host, &command.work_item_id)?;
        let encoded = serde_json::to_vec(command).map_err(|e| e.to_string())?;
        if encoded.len() > 16 * 1024 {
            return Err("Forum claim request exceeds 16 KiB".into());
        }
        let hash = format!("{:x}", Sha256::digest(encoded));
        guard.conn.with_tx(|db| {
            check_actor(db)?;
            let key = [SqlVal::from(actor), command.request_id.as_str().into()];
            let prior = db.query_cached(
                "SELECT request_hash,receipt FROM _vapor_forum_claim_receipts WHERE actor=?1 AND request_id=?2",
                &key,
            )?;
            if let Some(row) = prior.first() {
                if row.get_string(0) != hash {
                    return Err("The Forum claim request ID already names another operation".into());
                }
                return row.json(1).map_err(|e| e.to_string());
            }
            // Sample the deadline after taking the write lock, including contention from other processes.
            let now = clock();
            if now > i64::MAX as u64 {
                return Err("Invalid Forum claim clock".into());
            }
            if timed_scheme(db, &command.work_item_id)? == Some(false) {
                return Err("This ID already belongs to a legacy Forum task. Choose another work key".into());
            }
            let previous = read_task(db, &command.work_item_id)?;
            let before = previous.as_ref().map(|task| task.status.clone());
            let task = transition(command, actor, previous, now)?;
            let (overlapping_tasks, more_overlapping_tasks) = advisory_conflicts(db, &task, now)?;
            let event_seq = record_transition(db, host, &task, before.as_deref(), now)?;
            let receipt = ClaimReceipt {
                event_seq,
                work_item_id: task.id.clone(),
                fence: task.fence,
                holder: task.assignee.clone(),
                status: task.status.clone(),
                expires_at_secs: task.expires_at_secs,
                committed_at_secs: now,
                overlapping_tasks,
                more_overlapping_tasks,
            };
            let stamp = guard.stamp(now.saturating_mul(1000).max(now_ms_system()))?;
            write_claim(db, &stamp, &task, true)?;
            let json = serde_json::to_string(&receipt).map_err(|e| e.to_string())?;
            db.execute_cached(
                "INSERT INTO _vapor_forum_claim_receipts(actor,request_id,request_hash,task,fence,receipt)
                 VALUES(?1,?2,?3,?4,?5,?6)",
                &[
                    actor.into(), command.request_id.as_str().into(), hash.into(),
                    task.id.as_str().into(), task.fence.into(), json.into(),
                ],
            )?;
            Ok(receipt)
        })
    }
}
