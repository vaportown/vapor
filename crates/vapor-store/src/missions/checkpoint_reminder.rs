// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One reminder for the checkpoint required by an admitted pass. The independently
//! durable wrapper receipt and this host-only row each prevent a second attempt.

use super::*;

#[derive(Clone, Copy)]
pub enum ReminderStep<'a> {
    Preview,
    Claim(&'a str),
    Recheck(&'a str),
}

pub struct ReminderCheck<'a> {
    pub host: &'a str,
    pub run: &'a str,
    pub ended_at_ms: u64,
    pub step: ReminderStep<'a>,
}

impl VaporStore {
    /// Sample time and scope after acquiring the transaction. The independent
    /// durable marker is written before commit. A dropped acknowledgment cannot
    /// authorize another claim even if one of the two stores is restored.
    pub fn checkpoint_reminder(
        &self,
        check: ReminderCheck<'_>,
        current_time: impl FnOnce() -> Result<u64, String>,
        still_current: impl FnOnce(Option<crate::ChapterBinding>) -> bool,
        publish: impl FnOnce() -> Result<bool, String>,
    ) -> Result<bool, String> {
        let ReminderCheck {
            host,
            run: id,
            ended_at_ms,
            step,
        } = check;
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.clock.device_hex16() != crate::normalize_device_hex16(host) {
            return Ok(false);
        }
        guard.conn.with_tx(|db| {
            if !still_current(crate::history::chapter_binding_from(db, guard.clock.device_hex16(), host, id)?) {
                return Ok(false);
            }
            let now_ms = current_time()?;
            if ended_at_ms == 0 || now_ms.checked_sub(ended_at_ms).is_none_or(|age| age > 60_000) {
                return Ok(false);
            }
            let Some(row) = run_row(db, host, id)? else {
                return Ok(false);
            };
            let run = run_value(&row)?;
            let mission = require(db, host, &run.run.mission_id, now_ms / 1000)?;
            // Reservation advances the Mission's revision exactly once. An owner's
            // edit, pause then resume, or change of allowance supersedes this pass.
            if !run.launch_claimed
                || run.checkpoint.is_some()
                || run.estimated_settlement
                || run.actual_microfuel.is_some()
                || ended_at_ms / 1000 <= run.run.started_at_secs
                || mission.mission.status != MissionStatus::Active
                || mission.mission.active_run_id.as_deref() != Some(id)
                || run.admission.revision.checked_add(1) != Some(mission.mission.revision)
                || mission.brief_generation != row.get_u64(8)
            {
                return Ok(false);
            }
            // Both question mechanisms bind their first-party request to this pass.
            let waiting = db.query(
                "SELECT 1 FROM plugin_forum__questions WHERE id=?1 AND project=?2
                 UNION ALL SELECT 1 FROM notifications WHERE session=?3 AND state <> 'resolved'
                   AND (kind='needs_you' OR request IS NOT NULL) LIMIT 1",
                &[
                    format!("q-{id}").into(),
                    mission.mission.brief.project.as_str().into(),
                    id.into(),
                ],
            )?;
            if !waiting.is_empty() {
                return Ok(false);
            }
            if matches!(step,ReminderStep::Claim(_)) {
                db.exec_batch(
                "CREATE TABLE IF NOT EXISTS _vapor_mission_checkpoint_reminders(
                run_id TEXT PRIMARY KEY REFERENCES mission_runs(id) ON DELETE CASCADE, witness TEXT NOT NULL)",
                )?;
            } else if db.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='_vapor_mission_checkpoint_reminders'", &[])?.is_empty() {
                return Ok(matches!(step,ReminderStep::Preview));
            }
            let rows = db.query("SELECT witness FROM _vapor_mission_checkpoint_reminders WHERE run_id=?1", &[id.into()])?;
            let witness = match step {
                ReminderStep::Preview => return Ok(rows.is_empty()),
                ReminderStep::Recheck(witness) => return Ok(rows.first().is_some_and(|row| row.get_string(0) == witness)),
                ReminderStep::Claim(witness) if rows.is_empty() => witness,
                ReminderStep::Claim(_) => return Ok(false),
            };
            db.execute("INSERT INTO _vapor_mission_checkpoint_reminders(run_id,witness) VALUES(?1,?2)", &[id.into(),witness.into()])?;
            publish()
        })
    }
}
