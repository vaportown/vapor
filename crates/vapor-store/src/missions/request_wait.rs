// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local, versioned request parked by its originating Mission pass.
use super::*;

pub(super) const PREFIX: &str = MissionWake::MAILBOX_PREFIX;

pub(super) fn parts(key: &str) -> Result<(&str, u64), String> {
    let bad = || "invalid Mission mailbox reference".to_owned();
    let (id, version) = key
        .strip_prefix(PREFIX)
        .and_then(|k| k.split_once('.'))
        .ok_or_else(bad)?;
    let seen: u64 = version.parse().map_err(|_| bad())?;
    if !id.strip_prefix("ntf_").is_some_and(|s| {
        s.len() == 16
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) || seen > MAX_CLOCK
        || seen.to_string() != version
    {
        return Err(bad());
    }
    Ok((id, seen))
}

pub(super) fn bind(
    db: &SqliteConn,
    ledger: &Ledger,
    origin: &str,
    key: &str,
) -> Result<(), String> {
    let (id, seen) = parts(key)?;
    let m = &ledger.mission;
    let changed = db.execute_cached(
        "INSERT INTO _vapor_mission_request_waits(origin,key,host,mission,generation,notification,seen)
         SELECT ?1,?2,?3,?4,?5,n.id,n.updated FROM notifications n
         WHERE n.id=?6 AND n.updated=?7 AND n.mission=?4 AND n.session=?1
           AND n.origin='declared' AND n.kind='needs_you' AND n.need='question'
           AND n.key GLOB 'session/' || ?1 || '/ask/*' AND json_extract(n.request,'$.answer_path')='mailbox'
           AND (n.state!='resolved' OR json_extract(n.resolution,'$.reason') IN ('answered','expired'))",
        &[origin.into(),key.into(),m.host.as_str().into(),m.id.as_str().into(),ledger.brief_generation.into(),id.into(),seen.into()])?;
    if changed != 1 {
        return Err("this pass has no current mailbox with that version".into());
    }
    Ok(())
}

pub(super) fn ready(db: &SqliteConn, ledger: &Ledger, key: &str) -> Result<bool, String> {
    Ok(!db.query_cached(
        "SELECT 1 FROM _vapor_mission_mailboxes WHERE key=?1 AND host=?2 AND mission=?3 AND generation=?4
         AND reason IN ('answered','expired')",
        &[key.into(),ledger.mission.host.as_str().into(),ledger.mission.id.as_str().into(),ledger.brief_generation.into()])?.is_empty())
}

/// Whether a question outlives the session that asked it. A mission's question does, until
/// the mission is archived.
pub(crate) fn keeps_notification(
    db: &SqliteConn,
    session: &str,
    notification: &str,
    version: u64,
) -> Result<bool, String> {
    Ok(!db.query_cached(
        "SELECT 1 FROM notifications n JOIN missions m ON m.id=n.mission
         WHERE n.id=?2 AND m.status<>'archived'
         UNION ALL
         SELECT 1 FROM _vapor_mission_mailboxes b JOIN mission_records m ON m.id=b.mission AND m.host=b.host
         WHERE b.origin=?1 AND b.notification=?2 AND b.seen=?3 AND b.state!='resolved'
           AND b.generation=json_extract(m.data,'$.brief_generation')
           AND json_extract(m.data,'$.mission.status') IN ('active','paused')
           AND b.key=json_extract(m.data,'$.mission.brief.wake.key')",
        &[session.into(),notification.into(),version.into()])?.is_empty())
}

pub(super) fn withdraw(db: &SqliteConn, ledger: &Ledger, now: u64) -> Result<(), String> {
    let MissionWake::Event { key } = &ledger.mission.brief.wake else {
        return Ok(());
    };
    if !key.starts_with(PREFIX) {
        return Ok(());
    }
    let rows = db.query_cached(
        "SELECT notification,seen,origin FROM _vapor_mission_mailboxes
         WHERE host=?1 AND mission=?2 AND key=?3 AND generation=?4 AND state!='resolved'",
        &[
            ledger.mission.host.as_str().into(),
            ledger.mission.id.as_str().into(),
            key.as_str().into(),
            ledger.brief_generation.into(),
        ],
    )?;
    if let Some(row) = rows.first() {
        crate::notifications::withdraw_parked_in(
            db,
            &ledger.mission.host,
            now,
            &row.get_string(0),
            row.get_u64(1),
            &row.get_string(2),
        )?;
    }
    Ok(())
}

// A newly reserved continuation still belongs to the brief chosen before the answer.
// An owner editing the brief before launch can release that reservation immediately.
pub(super) fn reserved_continuation(
    db: &SqliteConn,
    host: &str,
    run: Option<&str>,
) -> Result<bool, String> {
    let Some(id) = run else { return Ok(false) };
    let rows = db.query_cached(
        "SELECT 1 FROM mission_runs WHERE id=?1 AND host=?2 AND launch_claimed=0 AND settled=0
        AND json_extract(admission,'$.brief.wake.key') GLOB 'vapor.request.v1/*'",
        &[id.into(), host.into()],
    )?;
    Ok(!rows.is_empty())
}

/// Recheck a reserved mailbox before writing a launch claim or publishing its task.
pub(super) fn may_launch(
    db: &SqliteConn,
    host: &str,
    run: &StoredMissionRun,
) -> Result<bool, String> {
    let MissionWake::Event { key } = &run.admission.brief.wake else {
        return Ok(true);
    };
    if !key.starts_with(PREFIX) {
        return Ok(true);
    }
    let mut ledger = require(db, host, &run.run.mission_id, run.run.started_at_secs)?;
    if ledger.mission.active_run_id.as_deref() != Some(&run.run.id) {
        return Ok(false);
    }
    if ledger.mission.status == MissionStatus::Active && ready(db, &ledger, key)? {
        return Ok(true);
    }
    release_unclaimed(db, host, &mut ledger)?;
    ledger.mission.pending_wake = false;
    ledger.mission.revision += 1;
    ledger.save(db)?;
    Ok(false)
}

/// Only host-generated, versioned questions from a Mission can propose this wake.
/// Admission is still checked in the protected checkpoint transaction.
pub(crate) fn proposal(row: &crate::notifications::NotificationRow) -> Option<MissionWake> {
    let c = &row.content;
    if c.refs.mission.is_none()
        || c.refs.session.is_none()
        || c.origin.how != vapor_notify::How::Declared
        || c.need != Some(vapor_notify::Need::Question)
        || c.kind != vapor_notify::Kind::NeedsYou
        || !c
            .request
            .as_ref()
            .is_some_and(|r| r.answer_path == vapor_notify::AnswerPath::Mailbox)
    {
        return None;
    }
    let key = format!("{PREFIX}{}.{}", row.id, row.life.updated.millis());
    parts(&key).ok()?;
    Some(MissionWake::Event { key })
}

impl StoredMissionRun {
    pub fn waits_for_mailbox(&self) -> bool {
        self.admission.brief.wake.is_mailbox()
    }
}

impl VaporStore {
    /// Verify this pass under the same write reservation as the private handoff.
    /// A competing edit, withdrawal or checkpoint cannot interleave with the claim.
    pub fn with_mission_mailbox_reply<T>(
        &self,
        host: &str,
        run: &StoredMissionRun,
        handoff: impl FnOnce(vapor_notify::Resolution) -> Result<T, String>,
    ) -> Result<T, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Err("mailbox belongs to another host".into());
        }
        guard.conn.with_tx(|db| {
            let rows = db.query_cached(
                "SELECT n.resolution FROM mission_runs r
                 JOIN mission_records m ON m.id=r.mission_id AND m.host=r.host
                 JOIN _vapor_mission_mailboxes b ON b.key=json_extract(r.admission,'$.brief.wake.key')
                     AND b.generation=r.brief_generation AND b.host=m.host AND b.mission=m.id
                 JOIN notifications n ON n.id=b.notification
                 WHERE r.id=?1 AND r.host=?2 AND r.launch_claimed=1 AND r.settled=0 AND r.checkpoint IS NULL
                   AND json_extract(m.data,'$.mission.status')='active'
                   AND json_extract(m.data,'$.mission.active_run_id')=r.id
                   AND json_extract(m.data,'$.brief_generation')=b.generation
                   AND b.reason IN ('answered','expired')",
                &[run.run.id.as_str().into(),host.into()])?;
            let row = rows.first().ok_or("the Mission mailbox no longer authorizes this pass")?;
            let reply = row.json(0).map_err(|_| "invalid mailbox disposition".to_owned())?;
            handoff(reply)
        })
    }
}
