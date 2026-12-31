// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A request, its edit history, and any change to a mission's open work
//! commit together. The daemon authorizes the caller and prepares Field
//! results before entering the write transaction.

pub mod delivery;
mod history;
pub(crate) mod notice;
mod upgrade;
use upgrade::upgrade_fence;

use crate::{
    VaporStore, missions,
    sqlite_ffi::{SqlRow, SqliteConn},
    verification::{Fence, WorkEvidence, decision},
};
use vapor_proto::work::UpgradeEdit;
use vapor_proto::{
    LandingPhase,
    work::{Dependency, Edit, Event, Goal, Record, Subject},
};

const STALE: &str = "The work changed. Read it again before editing.";

fn record(row: &SqlRow) -> Result<Record, String> {
    row.json(0)
        .map_err(|_| "Vapor could not read this work.".into())
}

pub(crate) fn read(conn: &SqliteConn, id: u64) -> Result<Record, String> {
    let rows = conn.query_cached("SELECT state FROM work_records WHERE id=?1", &[id.into()])?;
    record(rows.first().ok_or("No work has that number.")?)
}

fn event(row: &SqlRow) -> Result<Event, String> {
    Ok(Event {
        revision: row.get_u64(0),
        at: row.get_u64(1),
        actor: row.get_string(2),
        edit: row.json(3).map_err(|_| "Vapor could not read this edit.")?,
    })
}

pub(crate) fn mission_has_open_work(conn: &SqliteConn, id: &str) -> Result<bool, String> {
    let rows = conn.query_cached(
        "SELECT 1 FROM work_records WHERE owner=?1 AND open=1 LIMIT 1",
        &[Subject::Mission(id.into()).key().into()],
    )?;
    Ok(!rows.is_empty())
}

// Keep the same identity checks as a landing's merged head. An earlier
// cancellation can leave the queued commit in head_sha after a merge.
#[derive(serde::Deserialize)]
struct Landing {
    repo: String,
    pr: u64,
    url: String,
    phase: LandingPhase,
    head_sha: String,
    merged_head: Option<String>,
    merge_commit: Option<String>,
    failed_check: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    merge_checks_pending: bool,
    #[serde(default)]
    required_ready: bool,
}

fn landing(
    conn: &SqliteConn,
    host: &str,
    url: &str,
    head: &str,
    merged: bool,
) -> Result<Option<String>, String> {
    let rows = conn.query_cached(
        "SELECT repo,pr,phase,head_sha,state_json FROM landings
         WHERE host=?1 AND url=?2 AND cancel_requested IS NULL LIMIT 2",
        &[host.into(), url.into()],
    )?;
    check_landing(
        match rows.as_slice() {
            [row] => Some(row),
            _ => None,
        },
        url,
        head,
        merged,
    )
}

fn check_landing(
    row: Option<&SqlRow>,
    url: &str,
    head: &str,
    merged: bool,
) -> Result<Option<String>, String> {
    let Some(row) = row else {
        return Err("Vapor needs a tracked pull request for this URL.".into());
    };
    let state: Landing = row
        .json(4)
        .map_err(|_| "Vapor could not read this landing.")?;
    if state.repo != row.text(0)
        || state.pr != row.get_u64(1)
        || state.phase.as_str() != row.text(2)
        || state.url != url
        || head.is_empty()
        || head != row.text(3)
        || head != state.head_sha
    {
        return Err("The tracked pull request changed. Check its latest commit.".into());
    }
    if merged
        && (!matches!(state.phase, LandingPhase::Merged | LandingPhase::Advisory)
            || state.merged_head.as_deref() != Some(head))
    {
        return Err("Waiting for the tracked pull request to merge at the reviewed commit.".into());
    }
    let ready = match state.phase {
        LandingPhase::Checking | LandingPhase::Merging => state.required_ready,
        LandingPhase::Merged | LandingPhase::Advisory => state.merged_head.as_deref() == Some(head),
        LandingPhase::Failed | LandingPhase::Abandoned => false,
    };
    // A force merge can preserve a failed job. A merge receipt alone
    // cannot clear that failure, even for an advisory job.
    if !ready || state.merge_checks_pending || state.failed_check.is_some() {
        return Err("The landing has no passing result for this commit.".into());
    }
    if merged {
        let commit = state
            .merge_commit
            .filter(|s| {
                matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
            })
            .ok_or("No merge commit was recorded. Verify the landing on the forge.")?;
        return Ok(Some(commit));
    }
    Ok(None)
}

fn verify(
    conn: &SqliteConn,
    host: &str,
    work: &Record,
    fence: Option<&Fence>,
) -> Result<Option<String>, String> {
    for dep in &work.dependencies {
        if decision(conn, &work.project, &dep.topic)? != Some(dep.number) {
            return Err(format!(
                "The Field decision for {} changed. Read it again.",
                dep.topic
            ));
        }
    }
    if !work.checks.is_empty() {
        fence
            .ok_or("Run the required project checks before finishing.")?
            .validate_work(conn, work)?;
    }
    if let Some(target) = &work.target
        && let Some(url) = &target.url
    {
        return landing(
            conn,
            host,
            url,
            &target.head,
            work.until == Some(Goal::Merged),
        );
    }
    if matches!(work.until, Some(Goal::Checks | Goal::Merged)) {
        return Err("The tracked pull request is missing.".into());
    }
    Ok(None)
}

fn open_rows(conn: &SqliteConn, owner: Option<&Subject>) -> Result<Vec<SqlRow>, String> {
    let reviewer = match owner {
        Some(Subject::Session(id)) => Some(id.clone()),
        _ => None,
    };
    conn.query_cached(
        "SELECT state FROM work_records
             WHERE open=1 AND (?1 IS NULL OR owner=?1 OR json_extract(state,'$.target.reviewer')=?2)
             ORDER BY id",
        &[owner.map(Subject::key).into(), reviewer.into()],
    )
}

fn open_work(conn: &SqliteConn) -> Result<Vec<Record>, String> {
    open_rows(conn, None)?.iter().map(record).collect()
}

fn followup_digest(value: &impl serde::Serialize) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

// Keep message identity out of the public key and history. One local
// binding belongs to the answer that created the record. Only attaching
// its first wait can add another, for retries of that exact suggestion.
fn bind_followup(conn: &SqliteConn, binding: &str, key: &str) -> Result<(), String> {
    conn.execute_cached(
        "INSERT OR IGNORE INTO _vapor_meta(key,value) VALUES(?1,?2)",
        &[binding.into(), key.into()],
    )?;
    Ok(())
}

fn save_edit(
    conn: &SqliteConn,
    id: u64,
    current: &Record,
    actor: &str,
    edit: &Edit,
    effect_key: Option<String>,
) -> Result<(), String> {
    let state = serde_json::to_string(current).map_err(|e| e.to_string())?;
    let action = serde_json::to_string(edit).map_err(|e| e.to_string())?;
    conn.execute_cached(
        "UPDATE work_records SET owner=?2,open=?3,state=?4 WHERE id=?1",
        &[
            id.into(),
            current.owner.key().into(),
            current.open().into(),
            state.into(),
        ],
    )?;
    conn.execute_cached(
        "INSERT INTO work_events(work,revision,at,actor,edit,effect_key)
         VALUES(?1,?2,?3,?4,?5,?6)",
        &[
            id.into(),
            current.revision.into(),
            current.updated.into(),
            actor.into(),
            action.into(),
            effect_key.into(),
        ],
    )?;
    Ok(())
}

impl VaporStore {
    /// [sessions.open] A monitor ending, a green check, or a task going idle
    /// cannot release another wait. Read all owners from one committed snapshot.
    pub fn session_can_finish(&self, host: &str, id: &str, wrapper: &str) -> Result<bool, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| self.session_free(conn, host, id, wrapper, None))
        })
    }

    /// [sessions.open] Only the exact batch of merge receipts about to be
    /// delivered can be set aside, and only to ask for a summary. Closing
    /// the session must keep waiting for the delivery itself.
    pub fn session_can_summarize_merge(
        &self,
        host: &str,
        id: &str,
        wrapper: &str,
        carrier: &str,
        answer: u64,
        verified: impl Fn(&str) -> bool,
    ) -> Result<bool, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| {
                if !self.session_free(conn, host, id, wrapper, Some(carrier))? {
                    return Ok(false);
                }
                // A close, cancellation, or failed check on a sibling can end its
                // watch without leaving an open wait. Check every result since
                // the answer, and require every receipt in the batch to match.
                let rows = conn.query_cached(
                    "WITH recent AS (
                    SELECT l.id, CASE WHEN l.phase='merged' AND l.next_poll IS NULL
                      AND l.head_sha=json_extract(l.state_json,'$.head_sha')
                      AND l.repo=json_extract(l.state_json,'$.repo')
                      AND l.pr=json_extract(l.state_json,'$.pr')
                      AND ((NOT l.merge AND l.reviewed_head IS NULL AND l.reviewed_base IS NULL)
                        OR (l.reviewed_head=l.head_sha AND l.reviewed_base=json_extract(l.state_json,'$.base_ref')))
                      THEN l.state_json END AS receipt
                    FROM landings l JOIN landing_sessions s ON l.id=s.landing_id
                    WHERE l.host=?1 AND NOT s.muted AND s.session=?2 AND s.wrapper_session=?3
                      AND l.updated>=?5
                 ), batch AS (
                    SELECT id FROM session_inbox WHERE session=?2 AND wrapper_session=?3
                      AND state='claimed' AND source='landing' AND (id=?4 OR carrier=?4)
                 )
                 SELECT receipt FROM recent WHERE EXISTS (SELECT 1 FROM batch WHERE id=?4)
                   AND NOT EXISTS (
                     SELECT 1 FROM batch i LEFT JOIN recent l
                       ON i.id IN ('landing/'||l.id||'/merged', 'landing/'||l.id||'/merged/to/'||?2)
                     WHERE l.id IS NULL
                   )",
                    &[
                        host.into(),
                        id.into(),
                        wrapper.into(),
                        carrier.into(),
                        answer.into(),
                    ],
                )?;
                Ok(!rows.is_empty()
                    && rows
                        .iter()
                        .all(|row| row.get_opt_string(0).as_deref().is_some_and(&verified)))
            })
        })
    }

    fn session_free(
        &self,
        conn: &SqliteConn,
        host: &str,
        id: &str,
        wrapper: &str,
        merge: Option<&str>,
    ) -> Result<bool, String> {
        if host != self.device.host || id.is_empty() || wrapper.is_empty() {
            return Ok(false);
        }
        for name in [id, wrapper] {
            if !open_rows(conn, Some(&Subject::Session(name.to_owned())))?.is_empty() {
                return Ok(false);
            }
        }
        // Monitors use the store's short device ID. A terminal monitor retains
        // its last message ID even after delivery. The inbox owns that wait.
        // An input claim clears its text before the wrapper reports the result.
        // A revival belongs to the origin at issue, even after a new PR owner.
        let pending = conn.query_cached(
                "SELECT 1 WHERE
                  EXISTS (SELECT 1 FROM session_monitors WHERE host=?4 AND session_id IN (?2,?3)
                    AND phase NOT IN ('completed','cancelled','expired','session_closed'))
                  OR EXISTS (SELECT 1 FROM session_inbox WHERE (session IN (?2,?3) OR wrapper_session=?3)
                    AND state IN ('queued','claimed')
                    AND (?5 IS NULL OR state='queued' OR source<>'landing' OR session<>?2
                      OR wrapper_session<>?3 OR coalesce(carrier,id)<>?5))
                  OR EXISTS (SELECT 1 FROM peer_batches b
                    JOIN session_inbox i ON i.id=b.message
                    LEFT JOIN peer_conditions c ON c.message=i.id
                    WHERE i.session=?2 AND i.wrapper_session=?3 AND i.state='delivered' AND i.outcome='notified'
                      AND b.opened IS NULL AND b.revoked IS NULL AND c.resolution IS NULL)
                  OR EXISTS (SELECT 1 FROM _vapor_session_input WHERE host=?1 AND phase IN ('queued','unknown')
                    AND (json_extract(subject,'$.session_id')=?3
                        OR (phase='queued' AND json_extract(subject,'$.task_id')=?2)))
                  OR EXISTS (SELECT 1 FROM notifications WHERE session IN (?2,?3)
                    AND kind='needs_you' AND state<>'resolved' AND (urgency<>'passive' OR need='question'))
                  OR EXISTS (SELECT 1 FROM notification_deliveries d JOIN notifications n ON n.id=d.notification
                    WHERE n.session IN (?2,?3) AND d.surface='session_inbox' AND d.firing='answer')
                  OR EXISTS (SELECT 1 FROM landings l JOIN landing_sessions s ON l.id=s.landing_id
                    WHERE l.host=?1 AND NOT s.muted AND (s.session=?2 OR s.wrapper_session=?3)
                    AND (l.next_poll IS NOT NULL OR l.phase NOT IN ('merged','abandoned')))
                  OR EXISTS (SELECT 1 FROM landing_wait_messages WHERE host=?1 AND (session=?2 OR wrapper_session=?3))
                  OR EXISTS (SELECT 1 FROM tracked_prs t WHERE t.host=?1 AND t.origin_session IN (?2,?3)
                    AND (t.state NOT IN ('merged','closed') OR (t.state='merged' AND t.followup_json IS NOT NULL
                        AND json_extract(t.followup_json,'$.triggered_at_secs') IS NULL)))
                  OR EXISTS (SELECT 1 FROM pr_revivals WHERE host=?1 AND acked_at_secs IS NULL
                    AND json_extract(packet_json,'$.origin_session') IN (?2,?3))",
                &[host.into(),id.into(),wrapper.into(),self.device_hex16().into(),merge.map(str::to_owned).into()])?;
        // A pending sender warning has no inbox row until its first offer.
        Ok(pending.is_empty()
            && crate::peers::first_unclaimed(conn, wrapper, crate::now_ms() / 1000, 0)?.is_none())
    }

    pub fn work_fence(&self, work: &Record, fence: &Fence) -> Result<(), String> {
        self.read(|conn| conn.with_snapshot(|conn| fence.validate_work(conn, work)))
    }

    pub fn work_decision(&self, project: &str, topic: &str) -> Result<Option<u64>, String> {
        self.read(|conn| decision(conn, project, topic))
    }

    pub fn mission_has_open_work(&self, id: &str) -> Result<bool, String> {
        self.read(|conn| mission_has_open_work(conn, id))
    }

    pub fn work_landing(&self, url: &str, head: &str) -> Result<(), String> {
        self.work_landing_goal(url, head, false)
    }

    pub fn work_landing_goal(&self, url: &str, head: &str, merged: bool) -> Result<(), String> {
        self.read(|conn| landing(conn, &self.device.host, url, head, merged).map(|_| ()))
    }

    /// Creation order also holds after a clock correction. A session sees its
    /// own work and reviews assigned to that exact session.
    pub fn work_list(&self, owner: Option<&Subject>) -> Result<Vec<Record>, String> {
        self.read(|conn| open_rows(conn, owner))?
            .iter()
            .map(record)
            .collect()
    }

    pub fn work_get(&self, id: u64) -> Result<Record, String> {
        self.read(|conn| read(conn, id))
    }

    pub fn work_history(&self, id: u64, through: u64) -> Result<Vec<Event>, String> {
        self.read(|conn| {
            conn.query_cached(
                "SELECT revision,at,actor,edit FROM work_events
             WHERE work=?1 AND revision<=?2 ORDER BY revision DESC LIMIT 32",
                &[id.into(), through.into()],
            )
        })?
        .iter()
        .map(event)
        .collect()
    }

    /// Retrying a start returns the current record. The original owner can
    /// have transferred the work, so the caller must authorize the reply.
    #[allow(clippy::too_many_arguments)]
    pub fn work_start(
        &self,
        owner: &Subject,
        project: &str,
        key: &str,
        title: &str,
        next: &str,
        now: u64,
        folder: &str,
    ) -> Result<Record, String> {
        self.work_start_until(owner, project, key, title, next, now, folder, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn work_start_until(
        &self,
        owner: &Subject,
        project: &str,
        key: &str,
        title: &str,
        next: &str,
        now: u64,
        folder: &str,
        until: Option<Goal>,
    ) -> Result<Record, String> {
        self.write_tx(|conn| {
            self.start_record(
                conn, owner, project, key, title, next, now, folder, until, None,
            )
        })
    }

    /// [work.request] Store the actions and their conditions in one commit.
    /// Reserve room for explicit requests even if a client repeats itself or
    /// many unrelated sessions finish at once. A closed key stays closed.
    pub fn work_followups(
        &self,
        session: &str,
        project: &str,
        answer: &vapor_proto::work::Answer,
        now: u64,
    ) -> Result<bool, String> {
        let owner = Subject::Session(session.to_owned());
        self.write_tx(|conn| {
            let mut open = open_work(conn)?;
            let ours = open
                .iter()
                .filter(|r| r.origin == owner && r.key.starts_with("followup-"))
                .count();
            let mut room = 12_usize
                .saturating_sub(ours)
                .min(96_usize.saturating_sub(open.len()));
            let mut changed = false;
            for item in &answer.items {
                let source = answer
                    .source
                    .map(|id| {
                        followup_digest(&(session, project, id, &item.action))
                            .map(|hash| format!("work.source.{hash}"))
                    })
                    .transpose()?;
                let alias = format!("work.wait.{}", followup_digest(&(session, project, item))?);
                let known = conn.query_cached(
                    "SELECT key,value FROM _vapor_meta WHERE key IN (?1,?2)",
                    &[source.clone().into(), alias.as_str().into()],
                )?;
                if !known.is_empty() {
                    // A retry, edit, transfer, or closure keeps the original key
                    // reserved. Only the originating message may add a wait.
                    if let Some(reason) = &item.wait
                        && let Some(bound) = known
                            .iter()
                            .find(|row| Some(row.text(0)) == source.as_deref())
                        && let Some(current) = open
                            .iter_mut()
                            .find(|r| r.origin == owner && r.key == bound.text(1))
                        && current.open()
                        && current.revision == 1
                        && current.wait.is_none()
                        && current.project == project
                        && current.owner == owner
                        && current.next == item.action
                    {
                        let edit = Edit::Wait {
                            reason: reason.clone(),
                            next: current.next.clone(),
                        };
                        current.wait = Some(reason.clone());
                        current.revision += 1;
                        current.updated = now.max(current.updated);
                        save_edit(conn, current.id, current, "vapor", &edit, None)?;
                        bind_followup(conn, &alias, &current.key)?;
                        changed = true;
                    }
                    continue;
                }
                if room == 0 {
                    continue;
                }
                let digest = followup_digest(item)?;
                // Keep each part below the threshold for an opaque private
                // value so the normal Work key and snapshot checks apply.
                let key = format!(
                    "followup-{}.{}.{}.{}",
                    &digest[..8],
                    &digest[8..16],
                    &digest[16..24],
                    &digest[24..32]
                );
                let title = "Review a follow-up";
                let record = self.start_record(
                    conn,
                    &owner,
                    project,
                    &key,
                    title,
                    &item.action,
                    now,
                    "",
                    None,
                    item.wait.as_deref(),
                )?;
                if record.open() && !open.iter().any(|r| r.id == record.id) {
                    if let Some(source) = source {
                        bind_followup(conn, &source, &record.key)?;
                    }
                    open.push(record);
                    room -= 1;
                    changed = true;
                }
            }
            Ok(changed)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn start_record(
        &self,
        conn: &SqliteConn,
        owner: &Subject,
        project: &str,
        key: &str,
        title: &str,
        next: &str,
        now: u64,
        folder: &str,
        until: Option<Goal>,
        wait: Option<&str>,
    ) -> Result<Record, String> {
        let origin = owner.key();
        let rows = conn.query_cached(
            "SELECT state,initial_next FROM work_records WHERE origin=?1 AND start_key=?2",
            &[origin.as_str().into(), key.into()],
        )?;
        if let Some(row) = rows.first() {
            let current = record(row)?;
            if current.until != until
                || current.project != project
                || current.title != title
                || row.text(1) != next
            {
                return Err("That key started different work. Choose another key.".into());
            }
            return Ok(current);
        }
        let full = "SELECT 1 FROM work_records WHERE open=1 LIMIT 1 OFFSET 127";
        if !conn.query_cached(full, &[])?.is_empty() {
            return Err("Finish or cancel an open request before starting another.".into());
        }
        // The immediate transaction reserves the next number. Work is
        // closed in place so a delayed change can never name a new record.
        let max = conn.query_cached("SELECT coalesce(max(id),0) FROM work_records", &[])?;
        let id = max[0]
            .get_i64(0)
            .checked_add(1)
            .ok_or("No work numbers left.")?;
        let current = Record {
            upgrade: None,
            until,
            merge_commit: None,
            id: id as u64,
            key: key.into(),
            revision: 1,
            project: project.into(),
            created: now,
            updated: now,
            origin: owner.clone(),
            owner: owner.clone(),
            title: title.into(),
            next: next.into(),
            wait: wait.map(str::to_owned),
            hold: None,
            target: None,
            dependencies: Vec::new(),
            checks: Vec::new(),
            pending: None,
            result: None,
            cancelled: false,
        };
        let state = serde_json::to_string(&current).map_err(|e| e.to_string())?;
        conn.execute_cached(
            "INSERT INTO work_records(id,origin,start_key,initial_next,owner,open,state)
                 VALUES(?1,?2,?3,?4,?2,1,?5)",
            &[
                id.into(),
                origin.into(),
                key.into(),
                next.into(),
                state.into(),
            ],
        )?;
        if let Subject::Mission(mission) = owner {
            missions::work_changed(
                conn,
                &self.device.host,
                mission,
                current.id,
                Some(folder),
                now,
            )?;
        }
        Ok(current)
    }

    /// The edit runs under SQLite's write lock. It must use only the record
    /// and prepared inputs, and must not call back into the store.
    #[allow(clippy::too_many_arguments)]
    pub fn work_change(
        &self,
        id: u64,
        revision: u64,
        actor: &str,
        edit: &Edit,
        now: u64,
        fence: Option<&Fence>,
        destination: Option<&str>,
        change: impl FnOnce(&mut Record) -> Result<(), String>,
    ) -> Result<Record, String> {
        self.work_change_with_delivery(
            id,
            revision,
            actor,
            edit,
            now,
            fence,
            destination,
            None,
            change,
        )
    }

    /// Queue the assigned session's notice in the transaction that assigns it.
    #[allow(clippy::too_many_arguments)]
    pub fn work_change_with_delivery(
        &self,
        id: u64,
        revision: u64,
        actor: &str,
        edit: &Edit,
        now: u64,
        fence: Option<&Fence>,
        destination: Option<&str>,
        recipient: Option<&delivery::Recipient>,
        change: impl FnOnce(&mut Record) -> Result<(), String>,
    ) -> Result<Record, String> {
        self.write_tx(|conn| {
            let mut current = read(conn, id)?;
            let new = i64::try_from(revision)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or(STALE)?;
            if revision != current.revision {
                // [work.request] A lost claim reply can mean the runner started.
                // Replaying this edit must never issue a second start signal.
                if matches!(
                    edit,
                    Edit::Upgrade {
                        change: UpgradeEdit::Claim { .. }
                    }
                ) {
                    return Err(
                        "Read the job status before continuing. A claim cannot be repeated.".into(),
                    );
                }
                let rows = conn.query_cached(
                    "SELECT revision,at,actor,edit FROM work_events WHERE work=?1 AND revision=?2",
                    &[id.into(), new.into()],
                )?;
                if let Some(row) = rows.first()
                    && row.text(2) == actor
                    && event(row)?.edit == *edit
                {
                    return Ok(current);
                }
                return Err(STALE.into());
            }
            if !current.open() {
                return Err("This work has closed.".into());
            }
            if matches!(edit, Edit::Finish { .. }) {
                current.merge_commit = verify(conn, &self.device.host, &current, fence)?;
            }
            if let Edit::Rely { topic, number } = edit
                && decision(conn, &current.project, topic)? != Some(*number)
            {
                return Err("Read the current Field decision and use its number.".into());
            }
            // [work.request] A commit can return after a handoff and
            // intervening heads. The latest target alone loses its authors.
            if let Edit::Target { head, reviewer, .. } = edit {
                let actor = Subject::Session(reviewer.clone()).key();
                let authored = conn.query_cached(
                    "SELECT 1 FROM work_events WHERE work=?1 AND actor=?2
                     AND json_extract(edit,'$.target.head')=?3 LIMIT 1",
                    &[id.into(), actor.into(), head.as_str().into()],
                )?;
                if !authored.is_empty() {
                    return Err("Choose a reviewer who did not propose this commit.".into());
                }
            }
            let owner = current.owner.clone();
            let at = now.max(current.updated);
            change(&mut current)?;
            upgrade_fence(conn, &current, edit)?;
            // [work.request] A signed claim spends its job ID in the same
            // namespace as other external actions, even after settlement.
            let effect_key = match edit {
                Edit::Pending { key, .. } => Some(key.clone()),
                Edit::Upgrade {
                    change: UpgradeEdit::Claim { .. },
                } => Some(
                    current
                        .upgrade
                        .as_deref()
                        .ok_or("Read the current proposal.")?
                        .job
                        .clone(),
                ),
                _ => None,
            };
            if let Some(key) = &effect_key
                && !conn
                    .query_cached(
                        "SELECT 1 FROM work_events WHERE work=?1 AND effect_key=?2",
                        &[id.into(), key.as_str().into()],
                    )?
                    .is_empty()
            {
                return Err(
                    "This effect key has been used. Read its outcome before continuing.".into(),
                );
            }
            current.revision = new as u64;
            current.updated = at;
            save_edit(conn, id, &current, actor, edit, effect_key)?;
            delivery::record(conn, &current, edit, recipient, at)?;
            notice::changed(conn, &self.device.host, &current, edit, at)?;
            if !current.open() || current.owner != owner {
                if let Subject::Mission(from) = &owner {
                    missions::work_changed(conn, &self.device.host, from, id, None, at)?;
                }
                if current.open()
                    && let Subject::Mission(to) = &current.owner
                {
                    let folder =
                        destination.ok_or("Read the destination mission's folder first.")?;
                    missions::work_changed(conn, &self.device.host, to, id, Some(folder), at)?;
                }
            }
            Ok(current)
        })
    }
}

/// Current external blockers for a work record. The daemon controls which
/// details a reviewer may see. Finishing work rechecks them in the write.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WorkConditions {
    pub changed: Vec<Dependency>,
    /// Only a summary includes this hint. A pass still requires a worktree check.
    pub evidence: Option<Result<(), String>>,
    pub landing_error: Option<String>,
}

impl WorkConditions {
    fn check(
        record: &Record,
        current: impl Fn(&Dependency) -> bool,
        check_pr: impl FnOnce(&str, &str, bool) -> Result<(), String>,
        evidence: Option<&WorkEvidence>,
    ) -> Self {
        if !record.open() {
            return Self::default();
        }
        let changed = record
            .dependencies
            .iter()
            .filter(|dep| !current(dep))
            .cloned()
            .collect();
        let landing_error = record.target.as_ref().and_then(|target| {
            check_pr(
                target.url.as_deref()?,
                &target.head,
                record.until == Some(Goal::Merged),
            )
            .err()
        });
        Self {
            changed,
            evidence: evidence
                .filter(|_| !record.checks.is_empty())
                .map(|batch| batch.hint(record)),
            landing_error,
        }
    }
}

struct WorkSnapshot {
    records: Vec<Record>,
    decisions: Vec<SqlRow>,
    watches: Vec<SqlRow>,
    evidence: WorkEvidence,
}

impl WorkSnapshot {
    fn load(conn: &SqliteConn, host: &str, records: Vec<Record>) -> Result<Self, String> {
        // Bind each set as one array to keep the SQL fixed and avoid SQLite's
        // parameter limit when many work items refer to the same decision.
        let numbers: Vec<_> = records
            .iter()
            .filter(|r| r.open())
            .flat_map(|r| r.dependencies.iter().map(|dep| dep.number))
            .collect();
        let urls: Vec<_> = records
            .iter()
            .filter(|r| r.open())
            .filter_map(|r| r.target.as_ref()?.url.as_deref())
            .collect();
        let decisions = if numbers.is_empty() {
            Vec::new()
        } else {
            conn.query_cached(
                "SELECT id,project,topic FROM field_entries
                 WHERE kind='decision' AND ended IS NULL AND id IN (SELECT value FROM json_each(?1))
                 ORDER BY id",
                &[serde_json::to_string(&numbers)
                    .map_err(|e| e.to_string())?
                    .into()],
            )?
        };
        // As in landing(), a missing or ambiguous URL cannot supply a receipt.
        let watches = if urls.is_empty() {
            Vec::new()
        } else {
            let urls = serde_json::to_string(&urls).map_err(|e| e.to_string())?;
            conn.query_cached(
                "SELECT repo,pr,phase,head_sha,state_json,url FROM landings
                 WHERE host=?1 AND url IN (SELECT value FROM json_each(?2)) AND cancel_requested IS NULL
                 GROUP BY url HAVING count(*)=1 ORDER BY url",
                &[host.into(), urls.into()],
            )?
        };
        Ok(Self {
            evidence: WorkEvidence::load(conn, &records)?,
            records,
            decisions,
            watches,
        })
    }

    fn into_overview(self) -> Vec<(Record, WorkConditions)> {
        // The queries return keys in numeric and binary string order.
        // Search those rows directly instead of allocating two more indexes.
        let decisions = self.decisions;
        let watches = self.watches;
        self.records
            .into_iter()
            .map(|record| {
                let checks = WorkConditions::check(
                    &record,
                    |dep| {
                        decisions
                            .binary_search_by_key(&dep.number, |row| row.get_u64(0))
                            .is_ok_and(|i| {
                                decisions[i].text(1) == record.project
                                    && decisions[i].text(2) == dep.topic
                            })
                    },
                    |url, head, merged| {
                        let row = watches
                            .binary_search_by(|row| row.text(5).cmp(url))
                            .ok()
                            .map(|i| &watches[i]);
                        check_landing(row, url, head, merged).map(|_| ())
                    },
                    Some(&self.evidence),
                );
                (record, checks)
            })
            .collect()
    }
}

impl VaporStore {
    pub fn work_conditions(&self, record: &Record) -> WorkConditions {
        WorkConditions::check(
            record,
            |dep| self.work_decision(&record.project, &dep.topic) == Ok(Some(dep.number)),
            |url, head, merged| self.work_landing_goal(url, head, merged),
            None,
        )
    }

    /// Read open work and its decisions and landings from one SQLite snapshot.
    /// Decode the landing states after releasing the store lock.
    pub fn work_overview(&self) -> Result<Vec<(Record, WorkConditions)>, String> {
        let snapshot = self.work_snapshot(open_work)?;
        Ok(snapshot.into_overview())
    }

    /// Resolve blockers for a selection already scoped by the daemon.
    pub fn work_summaries(
        &self,
        records: Vec<Record>,
    ) -> Result<Vec<(Record, WorkConditions)>, String> {
        Ok(self.work_snapshot(|_| Ok(records))?.into_overview())
    }

    fn work_snapshot(
        &self,
        select: impl FnOnce(&SqliteConn) -> Result<Vec<Record>, String>,
    ) -> Result<WorkSnapshot, String> {
        self.read(|conn| {
            conn.with_snapshot(|conn| WorkSnapshot::load(conn, &self.device.host, select(conn)?))
        })
    }
}

#[cfg(test)]
mod tests;
