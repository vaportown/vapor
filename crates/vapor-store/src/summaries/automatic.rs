// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Which sessions get summaries, what the summaries may cost, and one receipt for each call.
use super::{
    SqliteConn, VaporStore,
    digest::{self, CapacityQuote, Measured, Request, Reserved},
};
use crate::history::{ChapterBinding, chapter_binding_from};
use vapor_proto::settings::SummarySources;

mod fallbacks;
pub use fallbacks::Fallback;

/// The family alias follows an available release. An exact choice never falls
/// through to another release or to the Mission router's maximum effort.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Choice {
    pub model: String,
    pub effort: String,
}
impl Default for Choice {
    fn default() -> Self {
        Self {
            model: "sonnet".into(),
            effort: "low".into(),
        }
    }
}
impl Choice {
    pub fn accepts(&self, model: &str) -> bool {
        (self.model == "sonnet" || self.model == model)
            && model.len() <= 100
            && model.strip_prefix("claude-sonnet-").is_some_and(|v| {
                v.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    && v.bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.'))
            })
    }

    fn valid(&self) -> bool {
        (self.model == "sonnet" || self.accepts(&self.model))
            && vapor_proto::chapters::SUMMARY_EFFORTS.contains(&self.effort.as_str())
    }
}

pub struct Settings<'a> {
    pub source: &'a str,
    pub daily: u64,
    pub turn: u64,
    pub choice: Choice,
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Policy {
    pub host_id: String,
    #[serde(flatten)]
    pub choice: Choice,
    pub fallbacks: Vec<Fallback>,
    pub reserved_microfuel: u64,
    pub over_turn_limit: bool,
    pub last_generated_at_secs: u64,
    pub last_issue: String,
    pub enabled: bool,
    pub source: String,
    pub daily_microfuel: u64,
    pub per_turn_microfuel: u64,
    pub used_microfuel: u64,
    pub since: u64,
    #[serde(rename = "revision")]
    epoch: u64,
}
#[derive(Clone, Debug)]
pub struct Work {
    pub host: String,
    pub record: String,
    pub policy: Policy,
    attempts: u64,
    seq: u64,
    expires_at: u64,
}

/// The queue points to the event that woke it. Use that clock even after a crash
/// or an upgrade. A title change republishes the task with its old update time.
fn expires_at(db: &SqliteConn, host: &str, task: &str, seq: u64) -> Result<u64, String> {
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;
    let subject = format!("session/{task}");
    let activity = db.query_cached(
        "SELECT seq, min(time,received)/1000, received/1000 FROM events
         WHERE subject=?1 AND host=?2 AND seq<=?3 AND trust='internal'
         AND (type='session.activity.changed' OR (type='session.updated'
              AND coalesce(json_extract(data,'$.state'),'') NOT IN ('exited','failed')))
         ORDER BY seq DESC LIMIT 1",
        &[subject.as_str().into(), host.into(), seq.into()],
    )?;
    let last = activity.first();
    let limit = last.map_or(u64::MAX, |row| row.get_u64(1) + DAY);
    let after = last.map_or(0, |row| row.get_u64(0));
    if after < seq {
        // The wrapper and the daemon can both report the same close. Only
        // the first one starts the hour, and it can't extend the day.
        let closed = db.query_cached(
            "SELECT min(time,received)/1000 FROM events
             WHERE subject=?1 AND host=?2 AND seq>?3 AND seq<=?4 AND trust='internal'
             AND type IN ('session.ended','session.updated') ORDER BY seq LIMIT 1",
            &[
                subject.as_str().into(),
                host.into(),
                after.into(),
                seq.into(),
            ],
        )?;
        return Ok(closed
            .first()
            .map_or(0, |row| limit.min(row.get_u64(0) + HOUR)));
    }
    // Rex can close a pane before its wrapper exits. The close changes a
    // facet without changing the time of the last turn.
    let closed = db.query_cached(
        r#"SELECT updated_at_secs, json_extract(record_json,'$.state') FROM core_tasks
           WHERE id=?1 AND (json_extract(record_json,'$.state') IN ('exited','failed')
                         OR json_extract(facets_json,'$."vapor.ended"') IS NOT NULL)"#,
        &[task.into()],
    )?;
    let Some(row) = closed.first() else {
        return Ok(limit);
    };
    let at = if matches!(row.text(1), "exited" | "failed") {
        row.get_u64(0)
    } else {
        last.map_or(0, |event| event.get_u64(2))
    };
    Ok(limit.min(at + HOUR))
}

/// Only a missing source consumes an index retry. A new turn deserves
/// a full retry window, even after recovering a long backlog.
pub enum Progress {
    Next,
    CaughtUp,
    Pending,
    Capacity,
    /// A newer event can wake this task before the fixed deadline.
    RecheckAt(u64),
    Deferred,
    Done,
}
pub enum SummaryResult {
    Published,
    Model,
    Capacity,
    Credits,
    AgyProfile,
    AgyExtensions,
    AgyPlan,
    Login,
    Price,
    HeliumPrice,
    Meter,
    EstimateMissing,
    EstimateLimit,
    Unavailable,
}

#[derive(Clone)]
pub struct Approval {
    pub job: Work,
    pub binding: ChapterBinding,
    pub session: String,
}

fn table(db: &SqliteConn, name: &str) -> Result<bool, String> {
    Ok(!db
        .query_cached(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
            &[name.into()],
        )?
        .is_empty())
}
fn installed(db: &SqliteConn) -> Result<bool, String> {
    table(db, "automatic_summaries")
}
fn has_options(db: &SqliteConn) -> Result<bool, String> {
    table(db, "automatic_summary_options")
}

pub(crate) fn migrate_queue(db: &SqliteConn) -> Result<(), String> {
    let columns = db.query("PRAGMA table_info(automatic_summary_queue)", &[])?;
    if !columns.is_empty() && !columns.iter().any(|c| c.text(1) == "queued") {
        // A retry changes due. The event gives the last known wake-up instead.
        db.exec_batch(
            "ALTER TABLE automatic_summary_queue ADD COLUMN queued INTEGER NOT NULL DEFAULT 0;
             UPDATE automatic_summary_queue SET queued=coalesce(
                 (SELECT received/1000 FROM events WHERE seq=automatic_summary_queue.seq),due);",
        )?;
    }
    Ok(())
}

fn used(db: &SqliteConn, host: &str, now: u64) -> Result<(u64, u64, bool), String> {
    let day = now - now % 86400;
    let totals = db.query_cached(
        "SELECT COALESCE(SUM(COALESCE(amount,reserved)),0),
                COALESCE(SUM(CASE WHEN amount IS NULL THEN reserved END),0),
                COALESCE(MAX(amount>reserved),0)
        FROM mission_digest_calls
        WHERE host=?1 AND mission='automatic-summaries' AND begun>=?2",
        &[host.into(), day.into()],
    )?;
    Ok((
        totals[0].get_u64(0),
        totals[0].get_u64(1),
        totals[0].get_u64(2) != 0,
    ))
}

fn policy(db: &SqliteConn, host: &str, now: u64) -> Result<Policy, String> {
    let mut p = Policy {
        host_id: host.into(),
        choice: Choice::default(),
        fallbacks: Vec::new(),
        reserved_microfuel: 0,
        over_turn_limit: false,
        last_generated_at_secs: 0,
        last_issue: String::new(),
        enabled: false,
        source: "off".into(),
        daily_microfuel: 0,
        per_turn_microfuel: 0,
        used_microfuel: 0,
        since: 0,
        epoch: 0,
    };
    if !installed(db)? {
        return Ok(p);
    }
    let rows = db.query_cached(
        "SELECT epoch,since,source,daily,per_turn FROM automatic_summaries WHERE host=?1",
        &[host.into()],
    )?;
    let Some(r) = rows.first() else { return Ok(p) };
    p.epoch = r.get_u64(0);
    p.since = r.get_u64(1);
    p.source = r.get_string(2);
    p.daily_microfuel = r.get_u64(3);
    p.per_turn_microfuel = r.get_u64(4);
    (p.used_microfuel, p.reserved_microfuel, p.over_turn_limit) = used(db, host, now)?;
    // Read legacy rows without changing their eligibility date or writing
    // during status and permission checks.
    if has_options(db)?
        && let Some(o) = db.query_cached(
            "SELECT scope,model,effort,last_generated,last_issue FROM automatic_summary_options WHERE host=?1 AND epoch=?2",
            &[host.into(), p.epoch.into()],
        )?.first()
    {
        if matches!(p.source.as_str(), "all" | "routed") {
            p.fallbacks = fallbacks::read(db, &p)?;
        }
        if matches!(p.source.as_str(), "selected" | "routed") {
            p.source = o.get_string(0);
            p.choice = Choice { model:o.get_string(1), effort:o.get_string(2) };
        }
        p.last_generated_at_secs = o.get_u64(3);
        p.last_issue = o.get_string(4);
    }
    if !matches!(p.source.as_str(), "off" | "all" | "claude")
        || !p.choice.valid()
        || !Fallback::valid(&p.fallbacks, &p.source, &p.choice)
    {
        return Err("Unreadable automatic summary settings".into());
    }
    if p.source == "all"
        && table(db, "automatic_summary_inputs")?
        && !db.query_cached(
            "SELECT 1 FROM automatic_summary_inputs WHERE host=?1 AND epoch=?2 AND provider='grok'",
            &[host.into(), p.epoch.into()],
        )?.is_empty()
    {
        p.source = SummarySources::INCLUDING_GROK.into();
    }
    p.enabled = p.source != "off";
    Ok(p)
}
impl Policy {
    pub fn revision(&self) -> u64 {
        self.epoch
    }

    pub fn allows_provider(&self, provider: &str) -> bool {
        // New destinations do not add new input sources. Keep even a
        // future session provider outside an existing "all" grant.
        self.enabled
            && SummarySources::parse(&self.source).is_some_and(|scope| scope.allows(provider))
    }

    fn covers_turn(&self) -> bool {
        !self.over_turn_limit
            && self.used_microfuel.saturating_add(self.per_turn_microfuel) <= self.daily_microfuel
    }

    pub fn gate(&self, provider: &str) -> vapor_proto::chapters::SummaryGate {
        use vapor_proto::chapters::SummaryGate;
        if !self.enabled {
            SummaryGate::Off
        } else if !self.allows_provider(provider) {
            SummaryGate::OutsideScope
        } else if !self.covers_turn() {
            SummaryGate::WaitingForFuel
        } else {
            SummaryGate::Enabled
        }
    }
}

impl Approval {
    fn current(&self, db: &SqliteConn, device: &str, now: u64) -> Result<bool, String> {
        let job = &self.job;
        let p = policy(db, &job.host, now)?;
        Ok(p.allows_provider(&self.binding.provider)
            && p.epoch == job.policy.epoch
            && p.choice == job.policy.choice
            && p.fallbacks == job.policy.fallbacks
            && p.since < now
            && self.binding.wrapper.is_some()
            && chapter_binding_from(db, device, &job.host, &job.record)?.as_ref()
                == Some(&self.binding))
    }
}

impl VaporStore {
    /// Read the approved writers, limits, and any delay together without taking work.
    pub fn summary_setting(
        &self,
        host: &str,
        now: u64,
    ) -> Result<(Policy, Option<String>), String> {
        self.read(|conn| {
            conn.with_snapshot(|db| {
                let p = policy(db, host, now)?;
                let Some(cutoff) = now.checked_sub(3600) else {
                    return Ok((p, None));
                };
                if !p.enabled
                    || p.since.max(p.last_generated_at_secs) > cutoff
                    || db
                        .query_cached(
                            "SELECT 1 FROM automatic_summary_queue WHERE host=?1 AND queued<=?2 LIMIT 1",
                            &[host.into(), cutoff.into()],
                        )?
                        .is_empty()
                {
                    return Ok((p, None));
                }
                // The allowance can stop the worker before it records an attempt.
                let issue = if p.over_turn_limit {
                    "overrun".into()
                } else if !p.covers_turn() {
                    "budget".into()
                } else {
                    p.last_issue.clone()
                };
                Ok((p, Some(issue)))
            })
        })
    }

    pub fn auto_summary_status(&self, host: &str, now: u64) -> Result<Policy, String> {
        self.read(|conn| conn.with_snapshot(|db| policy(db, host, now)))
    }
    pub fn set_auto_summary(
        &self,
        host: &str,
        source: &str,
        daily: u64,
        turn: u64,
        now: u64,
    ) -> Result<Policy, String> {
        self.configure_auto_summary(
            host,
            Settings {
                source,
                daily,
                turn,
                choice: Choice::default(),
                expected_revision: None,
            },
            now,
        )
    }

    pub fn configure_auto_summary(
        &self,
        host: &str,
        settings: Settings<'_>,
        now: u64,
    ) -> Result<Policy, String> {
        self.configure_summary_destinations(host, settings, None, now)
    }

    /// A client that knows about fallback destinations must name the current
    /// revision and send an explicit list, including [] to remove permission.
    pub fn configure_summary_destinations(
        &self,
        host: &str,
        settings: Settings<'_>,
        destinations: Option<&[Fallback]>,
        now: u64,
    ) -> Result<Policy, String> {
        let Settings {
            source,
            daily,
            turn,
            choice,
            expected_revision,
        } = settings;
        let fallbacks = destinations.unwrap_or_default();
        if host.is_empty()
            || (destinations.is_some() && expected_revision.is_none())
            || !Fallback::valid(fallbacks, source, &choice)
            || !choice.valid()
            || (source == "off" && choice != Choice::default())
            || !matches!(
                (source, daily, turn),
                ("off", 0, 0)
                    | (
                        "claude" | "all" | SummarySources::INCLUDING_GROK,
                        1..=10000,
                        1..=100
                    )
            )
            || turn > daily
        {
            return Err("Invalid automatic summary settings".into());
        }
        self.write_tx(|db| {
            db.exec_batch(include_str!("../digest_calls.sql"))?;
            db.exec_batch(include_str!("../automatic_summaries.sql"))?;
            // Retrying a save after a lost response must preserve the original
            // opt-in time, pending sessions and any matching in-flight work.
            let existing = policy(db, host, now)?;
            if expected_revision.is_some_and(|epoch| epoch != existing.epoch)
                || (source != "off" && destinations.is_none() && !existing.fallbacks.is_empty()) {
                return Err("Automatic summary settings changed".into());
            }
            let same_model_and_limits = existing.epoch > 0
                && existing.choice == choice
                && existing.daily_microfuel == daily * 1_000_000
                && existing.per_turn_microfuel == turn * 1_000_000;
            if same_model_and_limits && existing.source == source && existing.fallbacks == fallbacks {
                return Ok(existing);
            }
            // Keep the original scope for earlier readers. Only a grant
            // at this policy revision permits reading a Grok session.
            let include_grok = source == SummarySources::INCLUDING_GROK;
            let source = if include_grok { "all" } else { source };
            // The screen can widen the old Claude Code default to all three
            // clients. Keep the original start time, queue and event cursor.
            let session_writers = fallbacks == Fallback::SESSION_WRITERS;
            let adding_readers = !include_grok
                && !existing.allows_provider("grok")
                && same_model_and_limits
                && existing.enabled
                && existing.fallbacks.is_empty()
                && session_writers;
            // 0.7.85 can keep writing with Claude under "all". It cannot
            // decode a routed list that names Helium, even to turn it off.
            let stored_source = if !fallbacks.is_empty() && !session_writers {
                "routed"
            } else if choice == Choice::default() {
                source
            } else {
                "selected"
            };
            let (last_generated, last_issue) = if adding_readers {
                db.execute_cached(
                    "UPDATE automatic_summaries SET epoch=epoch+1,source=?2 WHERE host=?1",
                    &[host.into(), stored_source.into()],
                )?;
                (existing.last_generated_at_secs, existing.last_issue.as_str())
            } else {
                db.execute_cached("DELETE FROM automatic_summary_queue WHERE host=?1", &[host.into()])?;
                db.execute_cached(
                    "INSERT INTO automatic_summaries(host,epoch,since,source,daily,per_turn,cursor)
                    VALUES(?1,1,?2,?3,?4,?5,(SELECT COALESCE(MAX(seq),0) FROM events))
                    ON CONFLICT(host) DO UPDATE SET epoch=epoch+1,since=excluded.since,source=excluded.source,
                    daily=excluded.daily,per_turn=excluded.per_turn,cursor=excluded.cursor",
                    &[
                        host.into(),
                        now.into(),
                        stored_source.into(),
                        (daily * 1_000_000).into(),
                        (turn * 1_000_000).into(),
                    ],
                )?;
                (0, "")
            };
            db.execute_cached(
                "INSERT OR REPLACE INTO automatic_summary_options(host,epoch,scope,model,effort,last_generated,last_issue)
                 SELECT host,epoch,?2,?3,?4,?5,?6 FROM automatic_summaries WHERE host=?1",
                &[host.into(), source.into(), choice.model.into(), choice.effort.into(),
                  last_generated.into(), last_issue.into()],
            )?;
            fallbacks::write(db, host, fallbacks)?;
            db.execute_cached(
                "DELETE FROM automatic_summary_inputs WHERE host=?1",
                &[host.into()],
            )?;
            if include_grok {
                db.execute_cached(
                    "INSERT INTO automatic_summary_inputs(host,epoch,provider)
                     SELECT host,epoch,'grok' FROM automatic_summaries WHERE host=?1",
                    &[host.into()],
                )?;
            }
            policy(db, host, now)
        })
    }

    /// One diagnostic for the current policy. Store no conversation identifiers
    /// or content. A completion after withdrawal cannot describe the new policy.
    pub fn note_summary(&self, w: &Work, result: SummaryResult, now: u64) -> Result<(), String> {
        let issue = match result {
            SummaryResult::Published => "",
            SummaryResult::Model => "model",
            SummaryResult::Capacity => "capacity",
            SummaryResult::Credits => "credits",
            SummaryResult::AgyPlan => "agy-plan",
            SummaryResult::AgyProfile => "agy-profile",
            SummaryResult::AgyExtensions => "agy-extensions",
            SummaryResult::Login => "login",
            SummaryResult::Price => "price",
            SummaryResult::HeliumPrice => "helium-price",
            SummaryResult::Meter => "meter",
            SummaryResult::EstimateMissing => "estimate",
            SummaryResult::EstimateLimit => "turn-limit",
            SummaryResult::Unavailable => "unavailable",
        };
        self.write_tx(|db| {
            if !has_options(db)? {
                db.exec_batch(include_str!("../automatic_summaries.sql"))?;
            }
            // A legacy grant can finish its first call after an upgrade.
            // Derive its defaults from the database. A worker may only change
            // diagnostics, never the saved model or source scope.
            db.execute_cached(
                "INSERT OR REPLACE INTO automatic_summary_options(host,epoch,scope,model,effort)
                 SELECT host,epoch,source,'sonnet','low' FROM automatic_summaries
                 WHERE host=?1 AND epoch=?2 AND source IN ('all','claude')
                 AND NOT EXISTS (SELECT 1 FROM automatic_summary_options WHERE host=?1 AND epoch=?2)",
                &[w.host.as_str().into(),w.policy.epoch.into()],
            )?;
            db.execute_cached(
                "UPDATE automatic_summary_options SET last_issue=?3,
                 last_generated=CASE WHEN ?3='' THEN ?4 ELSE last_generated END
                 WHERE host=?1 AND epoch=?2 AND (last_issue<>?3 OR ?3='') AND EXISTS
                 (SELECT 1 FROM automatic_summaries WHERE host=?1 AND epoch=?2)",
                &[w.host.as_str().into(), w.policy.epoch.into(),issue.into(),now.into()],
            )?;
            Ok(())
        })
    }

    pub fn next_summary(&self, host: &str, now: u64) -> Result<Option<Work>, String> {
        self.next_summary_except(host, now, "")
    }
    /// A new event may replace a task's lease while its helper is still running.
    /// Keep that new sequence queued until the current attempt has settled.
    pub fn next_summary_except(
        &self,
        host: &str,
        now: u64,
        active: &str,
    ) -> Result<Option<Work>, String> {
        let inner = self.lock();
        if !installed(&inner.conn)? {
            return Ok(None);
        }
        let work = inner.conn.with_tx(|db| {
            let p = policy(db, host, now)?;
            if !p.enabled {
                return Ok(None);
            }
            let rows = db.query_cached("SELECT e.seq,e.subject,e.type,e.trust,e.host FROM events e
                 WHERE e.seq>(SELECT cursor FROM automatic_summaries WHERE host=?1) ORDER BY e.seq LIMIT 512", &[host.into()])?;
            for row in &rows {
                if row.get_string(3) != "internal"
                    || row.get_string(4) != host
                    || !matches!(
                        row.get_string(2).as_str(),
                        "session.updated" | "session.activity.changed" | "session.ended"
                    )
                {
                    continue;
                }
                let subject = row.get_string(1);
                let Some(task) = subject.strip_prefix("session/").filter(|t| !t.is_empty()) else {
                    continue;
                };
                db.execute_cached(
                    "INSERT INTO automatic_summary_queue(host,task,seq,due,queued) VALUES(?1,?2,?3,?4,?4)
                    ON CONFLICT(host,task) DO UPDATE SET seq=excluded.seq,due=excluded.due,attempts=0",
                    &[host.into(), task.into(), row.get_u64(0).into(), now.into()],
                )?;
            }
            if let Some(last) = rows.last() {
                db.execute_cached("UPDATE automatic_summaries SET cursor=?2 WHERE host=?1", &[host.into(), last.get_u64(0).into()])?;
            }
            // Bound cleanup after a long absence, just like event ingestion.
            for _ in 0..512 {
                let rows = db.query_cached(
                    "SELECT task,seq,attempts FROM automatic_summary_queue
                     WHERE host=?1 AND due<=?2 AND task<>?3 ORDER BY due,seq LIMIT 1",
                    &[host.into(), now.into(), active.into()],
                )?;
                let Some(row) = rows.first() else { return Ok(None) };
                let record = row.text(0);
                let seq = row.get_u64(1);
                let expires_at = expires_at(db, host, record, seq)?;
                if now >= expires_at {
                    db.execute_cached(
                        "DELETE FROM automatic_summary_queue WHERE host=?1 AND task=?2",
                        &[host.into(), record.into()],
                    )?;
                    continue;
                }
                if !p.covers_turn() {
                    return Ok(None);
                }
                db.execute_cached(
                    "UPDATE automatic_summary_queue SET due=?3,attempts=attempts+1 WHERE host=?1 AND task=?2",
                    &[host.into(), record.into(), now.saturating_add(180).min(expires_at).into()],
                )?;
                return Ok(Some(Work {
                    host: host.into(),
                    record: record.to_owned(),
                    policy: p,
                    seq,
                    attempts: row.get_u64(2),
                    expires_at,
                }));
            }
            Ok(None)
        })?;
        self.record_commit();
        Ok(work)
    }
    pub fn finish_summary(&self, w: &Work, progress: Progress, now: u64) -> Result<(), String> {
        let retry = match progress {
            Progress::Next => Some((now, 0)),
            Progress::Deferred => Some((now, w.attempts)),
            Progress::CaughtUp => Some((now.saturating_add(2), 0)),
            Progress::Capacity => Some((now.saturating_add(60), w.attempts)),
            Progress::RecheckAt(at) => Some((at, w.attempts)),
            Progress::Pending if w.attempts < 5 => {
                Some((now.saturating_add(2 << w.attempts), w.attempts + 1))
            }
            Progress::Pending | Progress::Done => None,
        };
        let inner = self.lock();
        let key = [
            w.host.as_str().into(),
            w.record.as_str().into(),
            w.seq.into(),
            w.policy.epoch.into(),
        ];
        if let Some((at, attempts)) = retry.filter(|_| now < w.expires_at) {
            // Time spent working on a turn or waiting for it to appear in
            // the index doesn't count toward the hour a summary has waited.
            let queued = match progress {
                Progress::Next | Progress::CaughtUp | Progress::Pending => now.into(),
                _ => crate::sqlite_ffi::SqlVal::Null,
            };
            inner.conn.execute_cached(
                "UPDATE automatic_summary_queue SET due=?5,attempts=?6,queued=coalesce(?7,queued)
                 WHERE host=?1 AND task=?2 AND seq=?3
                 AND (SELECT epoch FROM automatic_summaries WHERE host=?1)=?4",
                &[
                    w.host.as_str().into(),
                    w.record.as_str().into(),
                    w.seq.into(),
                    w.policy.epoch.into(),
                    at.min(w.expires_at).into(),
                    attempts.into(),
                    queued,
                ],
            )?;
        } else {
            inner.conn.execute_cached(
                "DELETE FROM automatic_summary_queue WHERE host=?1 AND task=?2 AND seq=?3
                 AND (SELECT epoch FROM automatic_summaries WHERE host=?1)=?4",
                &key,
            )?;
        }
        self.record_commit();
        Ok(())
    }
    pub fn summary_capacity(&self, host: &str, observed_at: u64) -> Result<CapacityQuote, String> {
        self.read(|conn| {
            Ok(CapacityQuote {
                observed_at,
                charged_since: digest::charged_since(conn, host, observed_at)?,
            })
        })
    }
    pub fn with_summary_approval<T>(
        &self,
        approval: &Approval,
        now: u64,
        action: impl FnOnce() -> T,
    ) -> Result<Option<T>, String> {
        self.write_tx(|db| Ok(approval.current(db, self.device_hex16(), now)?.then(action)))
    }
    /// Publish a non-content status only while an enabled grant could still
    /// reserve this specific input. Keep the reservation and publication locks
    /// in the same order as reserve_summary. A concurrent call wins.
    pub fn with_unreserved_summary<T>(
        &self,
        approval: &Approval,
        grant: &Request,
        lineage: (u64, u64),
        now: u64,
        action: impl FnOnce() -> T,
    ) -> Result<Option<T>, String> {
        let host = &approval.job.host;
        let key = digest::identity(host, grant, lineage.0, lineage.1)?;
        self.write_tx(|db| {
            if now >= approval.job.expires_at
                || !approval.current(db, self.device_hex16(), now)?
                || grant.session_id != approval.session
                || grant.max_microfuel != approval.job.policy.per_turn_microfuel
                || grant.vendors != approval.job.policy.vendors()
                || !policy(db, host, now)?.covers_turn()
                || !db
                    .query_cached(
                        "SELECT 1 FROM mission_digest_calls WHERE identity=?1",
                        &[key.into()],
                    )?
                    .is_empty()
            {
                return Ok(None);
            }
            Ok(Some(action()))
        })
    }

    /// Only a reservation for this exact source and predecessor can recover via an excerpt.
    pub fn attempted_summary(
        &self,
        host: &str,
        grant: &Request,
        generation: u64,
        previous: u64,
    ) -> Result<bool, String> {
        let key = digest::identity(host, grant, generation, previous)?;
        self.read(|conn| {
            Ok(!conn
                .query_cached("SELECT 1 FROM mission_digest_calls WHERE identity=?1 AND host=?2 AND mission='automatic-summaries'", &[key.into(), host.into()])?
                .is_empty())
        })
    }

    pub fn reserve_summary<G>(
        &self,
        (approval, grant): (&Approval, &Request),
        lineage: (u64, u64),
        (model, effort): (&str, &str),
        quote: CapacityQuote,
        at: u64,
        hold_source: impl FnOnce(&str, &str) -> Result<Option<G>, String>,
    ) -> Result<Reserved, String> {
        let inner = self.lock();
        // Use the publication lock order (store, then history). Keep the
        // history writer excluded through commit, including the rollback path.
        let mut source = None;
        let host = &*approval.job.host;
        let key = digest::identity(host, grant, lineage.0, lineage.1)?;
        let res = inner.conn.with_tx(|db| {
            if at >= approval.job.expires_at
                || !approval.current(db, self.device_hex16(), at)?
                || !approval.job.policy.permits_model(model)
                || approval.job.policy.choice.effort != effort
                || grant.session_id != approval.session
                || grant.max_microfuel != approval.job.policy.per_turn_microfuel
                || grant.vendors != approval.job.policy.vendors()
            {
                return Ok(Reserved::Refused("withdrawn"));
            }
            if !db.query_cached("SELECT 1 FROM mission_digest_calls WHERE identity=?1", &[key.as_str().into()])?.is_empty() {
                return Ok(Reserved::Refused("duplicate"));
            }
            let since = quote.observed_at;
            if since > at
                || at - since > 300
                || digest::charged_since(db, host, since)? != quote.charged_since
                || !db
                    .query_cached("SELECT 1 FROM mission_digest_calls WHERE host=?1 AND amount IS NULL AND begun>=?2 LIMIT 1", &[host.into(), since.saturating_sub(120).into()])?
                    .is_empty()
            {
                return Ok(Reserved::Refused("capacity"));
            }
            let (spent, _, over_turn_limit) = used(db, host, at)?;
            if over_turn_limit || spent.saturating_add(grant.max_microfuel)
                > approval.job.policy.daily_microfuel
            {
                return Ok(Reserved::Refused("budget"));
            }
            source = hold_source(host, &approval.session)?;
            if source.is_none() {
                return Ok(Reserved::Refused("withdrawn"));
            }
            db.execute_cached(
                "INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved) VALUES(?1,?2,'automatic-summaries',?1,?3,?4,?5)",
                &[
                    key.into(),
                    host.into(),
                    model.into(),
                    at.into(),
                    grant.max_microfuel.into(),
                ],
            )?;
            Ok(Reserved::Granted)
        })?;
        self.record_commit();
        Ok(res)
    }
    pub fn charge_summary(
        &self,
        host: &str,
        grant: &Request,
        lineage: (u64, u64),
        cost: Measured<'_>,
        at: u64,
    ) -> Result<bool, String> {
        if cost.microfuel > i64::MAX as u64 || cost.basis.is_empty() || cost.basis.len() > 128 {
            return Ok(false);
        }
        let key = digest::identity(host, grant, lineage.0, lineage.1)?;
        self.write_tx(|db| {
            let rows = db.query_cached("SELECT amount,basis FROM mission_digest_calls WHERE identity=?1 AND mission='automatic-summaries' AND host=?2", &[key.as_str().into(), host.into()])?;
            let Some(r) = rows.first() else {
                return Ok(false);
            };
            if r.0[0].as_i64().is_some() {
                return Ok(r.get_u64(0) == cost.microfuel && r.get_string(1) == cost.basis);
            }
            db.execute_cached(
                "UPDATE mission_digest_calls SET amount=?2,basis=?3 WHERE identity=?1",
                &[
                    key.as_str().into(),
                    cost.microfuel.into(),
                    cost.basis.into(),
                ],
            )?;
            db.execute_cached("INSERT INTO mission_budget_entries(owner,budget_id,effect,movement,amount,at) VALUES('automatic-summaries','turn.summarize',?1,'charge',?2,?3)", &[key.into(), cost.microfuel.into(), at.into()])?;
            Ok(true)
        })
    }
}

#[cfg(test)]
fn session_event(store: &VaporStore, host: &str, kind: &str, state: &str, at: u64) {
    store
        .inner
        .lock()
        .unwrap()
        .conn
        .execute_cached(
            "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
         VALUES('test',?1,'state',?2,?2,?4,'session/task','internal',json_object('state',?3))",
            &[kind.into(), (at * 1000).into(), state.into(), host.into()],
        )
        .unwrap();
}

#[test]
fn a_summary_warning_needs_an_hour_of_waiting_without_a_publication() {
    let dir = crate::TestDir::new("summary-delay");
    let open = || VaporStore::open(&dir.join("vapor.db"), "fixture").unwrap();
    let db = open();
    let host = "fixture";
    db.set_auto_summary(host, "all", 20, 2, 1).unwrap();
    let (policy, issue) = db.summary_setting(host, 5000).unwrap();
    assert!(policy.enabled && issue.is_none());
    session_event(&db, host, "session.updated", "idle", 5000);
    let job = db.next_summary(host, 5000).unwrap().unwrap();
    db.note_summary(&job, SummaryResult::Price, 5000).unwrap();
    db.finish_summary(&job, Progress::Capacity, 5000).unwrap();
    // New turns wake the writer without starting the hour over.
    session_event(&db, host, "session.activity.changed", "working", 8500);
    let job = db.next_summary(host, 8500).unwrap().unwrap();
    db.finish_summary(&job, Progress::Capacity, 8500).unwrap();
    drop(db);
    let db = open();
    let delay = |now| db.summary_setting(host, now).unwrap().1;
    assert_eq!(delay(8599), None);
    assert_eq!(delay(8600).as_deref(), Some("price"));
    let job = db.next_summary(host, 8600).unwrap().unwrap();
    db.note_summary(&job, SummaryResult::EstimateMissing, 8600)
        .unwrap();
    assert_eq!(delay(8600).as_deref(), Some("estimate"));
    db.note_summary(&job, SummaryResult::EstimateLimit, 8600)
        .unwrap();
    assert_eq!(delay(8600).as_deref(), Some("turn-limit"));
    for (result, explanation) in [
        (SummaryResult::AgyProfile, "agy-profile"),
        (SummaryResult::AgyExtensions, "agy-extensions"),
        (SummaryResult::AgyPlan, "agy-plan"),
        (SummaryResult::HeliumPrice, "helium-price"),
    ] {
        db.note_summary(&job, result, 8600).unwrap();
        assert_eq!(delay(8600).as_deref(), Some(explanation));
    }
    db.note_summary(&job, SummaryResult::Credits, 8600).unwrap();
    assert_eq!(delay(8600).as_deref(), Some("credits"));
    db.note_summary(&job, SummaryResult::Published, 8601)
        .unwrap();
    db.note_summary(&job, SummaryResult::Meter, 8602).unwrap();
    assert_eq!(delay(12200), None);
    assert_eq!(delay(12201).as_deref(), Some("meter"));
    db.finish_summary(&job, Progress::Done, 12202).unwrap();
    assert_eq!(delay(12202), None);
    db.set_auto_summary(host, "off", 0, 0, 12203).unwrap();
    let (policy, issue) = db.summary_setting(host, 16000).unwrap();
    assert!(!policy.enabled && issue.is_none());
}

/// A session in the middle of a long turn has nothing to summarize yet. Its events keep it in the
/// queue, but no summary waits, so there is no delay to explain.
#[test]
fn second_look_a_long_turn_is_no_summary_that_waits() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let host = "fixture";
    db.set_auto_summary(host, "all", 20, 2, 1).unwrap();
    for at in (5000..=9000).step_by(30) {
        session_event(&db, host, "session.activity.changed", "working", at);
        let job = db.next_summary(host, at).unwrap().unwrap();
        db.finish_summary(&job, Progress::Pending, at).unwrap();
    }
    let (policy, issue) = db.summary_setting(host, 9000).unwrap();
    assert!(policy.enabled && issue.is_none());
}

#[test]
fn the_warning_counts_only_the_wait_since_the_last_progress() {
    for progress in [Progress::Next, Progress::CaughtUp, Progress::Pending] {
        let host = "fixture";
        let db = VaporStore::open_in_memory(host).unwrap();
        db.set_auto_summary(host, "all", 20, 2, 1).unwrap();
        session_event(&db, host, "session.updated", "idle", 5000);
        let take = |at| db.next_summary(host, at).unwrap().unwrap();
        db.finish_summary(&take(5000), progress, 5010).unwrap();
        let job = take(5020);
        db.note_summary(&job, SummaryResult::Price, 5020).unwrap();
        db.finish_summary(&job, Progress::Capacity, 5020).unwrap();
        db.finish_summary(&take(5080), Progress::Deferred, 5080)
            .unwrap();
        db.finish_summary(&take(5081), Progress::RecheckAt(5200), 5081)
            .unwrap();
        assert_eq!(db.summary_setting(host, 8609).unwrap().1, None);
        assert_eq!(
            db.summary_setting(host, 8610).unwrap().1.as_deref(),
            Some("price")
        );
    }
}

#[test]
fn an_old_queue_keeps_its_wait_and_checks_the_allowance_again_at_midnight() {
    let dir = crate::TestDir::new("summary-wait-upgrade");
    let open = || VaporStore::open(&dir.join("vapor.db"), "fixture").unwrap();
    let db = open();
    let host = "fixture";
    db.set_auto_summary(host, "all", 20, 2, 1).unwrap();
    session_event(&db, host, "session.updated", "idle", 80000);
    let job = db.next_summary(host, 80000).unwrap().unwrap();
    db.note_summary(&job, SummaryResult::Capacity, 80000)
        .unwrap();
    db.finish_summary(&job, Progress::Capacity, 80000).unwrap();
    db.lock()
        .conn
        .exec_batch(
            "ALTER TABLE automatic_summary_queue DROP COLUMN queued;
         INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved,amount)
         VALUES('today','fixture','automatic-summaries','a','model',80001,19000000,19000000);",
        )
        .unwrap();
    drop(db);
    let db = open();
    let issue = |now| db.summary_setting(host, now).unwrap().1;
    assert_eq!(issue(83599), None);
    assert_eq!(issue(83600).as_deref(), Some("budget"));
    db.lock()
        .conn
        .exec_batch("UPDATE mission_digest_calls SET reserved=2000000,amount=2100000 WHERE identity='today'")
        .unwrap();
    assert_eq!(issue(83601).as_deref(), Some("overrun"));
    assert_eq!(issue(86400).as_deref(), Some("capacity"));
    assert!(db.next_summary(host, 86400).unwrap().is_some());
}

#[test]
fn a_capacity_wait_ends_after_a_day_even_across_restart() {
    let dir = crate::TestDir::new("summary-wait");
    let open = || VaporStore::open(&dir.join("vapor.db"), "fixture").unwrap();
    let db = open();
    db.set_auto_summary("fixture", "all", 20, 2, 1).unwrap();
    session_event(&db, "fixture", "session.updated", "idle", 100);
    let end = 100 + 86_400;
    let job = db.next_summary("fixture", 100).unwrap().unwrap();
    db.finish_summary(&job, Progress::Capacity, 100).unwrap();
    // A crash leaves the last attempt leased. Its timeout cannot extend the wait.
    let last = db.next_summary("fixture", end - 1).unwrap().unwrap();
    drop(db);
    let db = open();
    assert!(db.next_summary("fixture", end).unwrap().is_none());
    db.finish_summary(&last, Progress::Capacity, end).unwrap();
    assert!(db.next_summary("fixture", end + 600).unwrap().is_none());
    // Republish the old state, as a title change would.
    session_event(&db, "fixture", "session.updated", "idle", 100);
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute_cached(
            "UPDATE events SET received=?1 WHERE seq=(SELECT max(seq) FROM events)",
            &[((end + 601) * 1000).into()],
        )
        .unwrap();
    assert!(db.next_summary("fixture", end + 601).unwrap().is_none());
    session_event(
        &db,
        "fixture",
        "session.activity.changed",
        "working",
        end + 602,
    );
    assert!(db.next_summary("fixture", end + 602).unwrap().is_some());
}

#[test]
fn a_close_near_the_end_of_the_day_does_not_buy_another_hour() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    db.set_auto_summary("fixture", "all", 20, 2, 1).unwrap();
    session_event(&db, "fixture", "session.updated", "idle", 100);
    session_event(&db, "fixture", "session.ended", "", 86_400);
    let job = db.next_summary("fixture", 86_440).unwrap().unwrap();
    db.finish_summary(&job, Progress::Capacity, 86_440).unwrap();
    assert!(db.next_summary("fixture", 86_500).unwrap().is_none());
}

#[test]
fn a_closed_rex_pane_expires_even_without_a_wrapper_exit() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    db.set_auto_summary("fixture", "all", 20, 2, 1).unwrap();
    let mut task = crate::tests::sample_task("task", "review", 100);
    task.facets.insert("vapor.ended".into(), "closed".into());
    db.upsert_task(&task).unwrap();
    session_event(&db, "fixture", "session.updated", "working", 100);
    let job = db.next_summary("fixture", 3_640).unwrap().unwrap();
    db.finish_summary(&job, Progress::Capacity, 3_640).unwrap();
    assert!(db.next_summary("fixture", 3_700).unwrap().is_none());
}

#[test]
fn a_close_shortens_a_capacity_wait_and_only_activity_can_restart_it() {
    for (kind, state) in [
        ("session.ended", ""),
        ("session.updated", "exited"),
        ("session.updated", "failed"),
    ] {
        let db = VaporStore::open_in_memory("fixture").unwrap();
        db.set_auto_summary("fixture", "all", 20, 2, 1).unwrap();
        let next = |now| db.next_summary("fixture", now).unwrap();
        session_event(&db, "fixture", "session.updated", "working", 10);
        let first = next(10).unwrap();
        db.finish_summary(&first, Progress::Capacity, 10).unwrap();
        session_event(&db, "fixture", kind, state, 100);
        let closing = next(100).unwrap();
        db.finish_summary(&closing, Progress::Capacity, 100)
            .unwrap();
        let last = next(3_640).unwrap();
        db.finish_summary(&last, Progress::Capacity, 3_640).unwrap();
        assert!(next(3_700).is_none());
        session_event(&db, "fixture", "session.updated", "exited", 4_000);
        assert!(next(4_000).is_none());
        assert!(next(2_000_000).is_none());
        session_event(&db, "fixture", "session.updated", "working", 2_000_001);
        let reopened = next(2_000_001).unwrap();
        db.finish_summary(&last, Progress::Done, 2_000_002).unwrap();
        db.finish_summary(&reopened, Progress::Capacity, 2_000_002)
            .unwrap();
        assert!(next(2_000_062).is_some());
    }
}

#[test]
fn late_turn_keeps_the_entire_retry_window_after_catchup_and_capacity_waits() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let host = "fixture";
    db.set_auto_summary(host, "all", 20, 2, 10).unwrap();
    db.inner.lock().unwrap().conn.execute_cached(
        "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
         VALUES('test','session.ended','state',11,11,'fixture','session/mission-review','internal','{}')", &[]).unwrap();
    let mut now = 11;
    let take = |at| db.next_summary(host, at).unwrap().unwrap();
    let wait = |at| assert!(db.next_summary(host, at).unwrap().is_none());
    for _ in 0..6 {
        let job = take(now);
        assert_eq!(job.record, "mission-review");
        db.finish_summary(&job, Progress::Next, now).unwrap();
    }
    db.finish_summary(&take(now), Progress::CaughtUp, now)
        .unwrap();
    wait(now + 1);
    now += 2;
    for _ in 0..6 {
        db.finish_summary(&take(now), Progress::Capacity, now)
            .unwrap();
        wait(now + 59);
        now += 60;
    }
    for delay in [2, 4, 8, 16, 32] {
        db.finish_summary(&take(now), Progress::Pending, now)
            .unwrap();
        wait(now + delay - 1);
        now += delay;
    }
    db.finish_summary(&take(now), Progress::Pending, now)
        .unwrap();
    wait(now + 3600);
    assert_eq!(db.auto_summary_status(host, now).unwrap().used_microfuel, 0);
}

#[test]
fn daily_allowance_seeks_to_midnight_and_counts_pending_calls_once() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    db.set_auto_summary("fixture", "all", 5, 1, 1).unwrap();
    {
        let guard = db.inner.lock().unwrap();
        let conn = &guard.conn;
        conn.exec_batch(
            "INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved,amount)
             VALUES('older','fixture','automatic-summaries','a','model',86399,1000000,NULL),
                   ('pending','fixture','automatic-summaries','b','model',86400,1000000,NULL),
                   ('finished','fixture','automatic-summaries','c','model',86401,1000000,42000),
                   ('remote','other','automatic-summaries','d','model',86401,1000000,60000),
                   ('manual','fixture','other','e','model',86401,1000000,NULL);"
        ).unwrap();
        // The queue wakes on every event. Its day range needs an index whose
        // leading fields are the host and call time, even with no prior calls.
        let fields = conn
            .query_cached("PRAGMA index_info(automatic_summary_allowance)", &[])
            .unwrap();
        assert_eq!(
            fields
                .iter()
                .take(2)
                .map(|row| row.get_string(2))
                .collect::<Vec<_>>(),
            ["host", "begun"]
        );
    }
    let today = db.auto_summary_status("fixture", 86402).unwrap();
    assert_eq!(
        (today.used_microfuel, today.reserved_microfuel),
        (1042000, 1000000)
    );
    use vapor_proto::chapters::SummaryGate;
    assert_eq!(today.gate("codex"), SummaryGate::Enabled);
    // Count a held reservation once, include the cost of the next call,
    // and test the exact limit on the same side as next_summary.
    let tighter = db
        .set_auto_summary("fixture", "claude", 2, 1, 86403)
        .unwrap();
    assert_eq!(tighter.gate("codex"), SummaryGate::OutsideScope);
    assert_eq!(tighter.gate("claude"), SummaryGate::WaitingForFuel);
    let mut exact = tighter.clone();
    exact.used_microfuel = 1_000_000;
    assert_eq!(exact.gate("claude"), SummaryGate::Enabled);
    let tomorrow = db.auto_summary_status("fixture", 172800).unwrap();
    assert_eq!(tomorrow.gate("claude"), SummaryGate::Enabled);
    assert_eq!(
        (tomorrow.used_microfuel, tomorrow.reserved_microfuel),
        (0, 0)
    );
}

#[test]
fn a_busy_session_keeps_new_events_and_deferred_work_rechecks_the_shared_allowance() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let host = "fixture";
    db.set_auto_summary(host, "all", 2, 1, 10).unwrap();
    let event = |record: &str| {
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute_cached(
                "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
             VALUES('test','session.updated','state',11,11,'fixture',?1,'internal','{}')",
                &[format!("session/{record}").into()],
            )
            .unwrap();
    };
    event("active");
    let active = db.next_summary(host, 11).unwrap().unwrap();
    event("active");
    event("next");
    let other = db
        .next_summary_except(host, 12, &active.record)
        .unwrap()
        .unwrap();
    assert_eq!(other.record, "next");
    assert!(
        db.next_summary_except(host, 12, &active.record)
            .unwrap()
            .is_none()
    );
    db.finish_summary(&active, Progress::Done, 13).unwrap();
    db.finish_summary(&other, Progress::Deferred, 13).unwrap();
    let newer = db.next_summary(host, 13).unwrap().unwrap();
    assert_eq!(newer.record, active.record);
    assert!(newer.seq > active.seq);
    // Waiting for a different turn's helper consumes no missing-source retry.
    for _ in 0..8 {
        let deferred = db
            .next_summary_except(host, 13, &active.record)
            .unwrap()
            .unwrap();
        assert_eq!((deferred.seq, deferred.attempts), (other.seq, 0));
        db.finish_summary(&deferred, Progress::Deferred, 13)
            .unwrap();
    }
    // A measured charge and a separate unsettled reservation both count.
    db.inner.lock().unwrap().conn.exec_batch(
        "INSERT INTO mission_digest_calls(identity,host,mission,effect,model,begun,reserved,amount)
         VALUES('a','fixture','automatic-summaries','a','model',13,1000000,450000),
               ('b','fixture','automatic-summaries','b','model',13,1000000,NULL);",
    ).unwrap();
    assert!(db.next_summary(host, 14).unwrap().is_none());
    let status = serde_json::to_value(db.auto_summary_status(host, 14).unwrap()).unwrap();
    assert_eq!(status["used_microfuel"], 1_450_000);
    assert_eq!(status["reserved_microfuel"], 1_000_000);
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("UPDATE mission_digest_calls SET amount=550000 WHERE identity='b';")
        .unwrap();
    let retry = db.next_summary(host, 15).unwrap().unwrap();
    assert_eq!(retry.seq, other.seq);
    assert_eq!(retry.policy.used_microfuel, 1_000_000);
    db.set_auto_summary(host, "off", 0, 0, 16).unwrap();
    db.finish_summary(&retry, Progress::Deferred, 16).unwrap();
    db.set_auto_summary(host, "all", 2, 1, 17).unwrap();
    assert!(db.next_summary(host, 200).unwrap().is_none());
}

#[test]
fn replaying_enabled_settings_preserves_consent_and_pending_work_until_a_real_change() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let host = "fixture";
    let set =
        |source, daily, turn, now| db.set_auto_summary(host, source, daily, turn, now).unwrap();
    let first = set("all", 20, 2, 10);
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute_cached(
            "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
         VALUES('test','session.ended','state',11,11,'fixture','session/replay','internal','{}')",
            &[],
        )
        .unwrap();
    let job = db.next_summary(host, 11).unwrap().unwrap();
    db.finish_summary(&job, Progress::Capacity, 11).unwrap();
    let again = set("all", 20, 2, 12);
    assert_eq!((again.since, again.epoch), (first.since, first.epoch));
    assert!(db.next_summary(host, 70).unwrap().is_none());
    let retry = db.next_summary(host, 71).unwrap().unwrap();
    assert_eq!(retry.record, job.record);
    assert_eq!(retry.seq, job.seq);
    db.finish_summary(&retry, Progress::Next, 71).unwrap();
    let mut previous = first;
    for (source, daily, turn, now) in [
        ("all", 21, 2, 72),
        ("all", 21, 1, 73),
        ("claude", 21, 1, 74),
        ("off", 0, 0, 75),
        ("claude", 21, 1, 76),
    ] {
        let next = set(source, daily, turn, now);
        assert_eq!((next.since, next.epoch), (now, previous.epoch + 1));
        assert!(db.next_summary(host, now).unwrap().is_none());
        previous = next;
    }
}

#[test]
fn a_decline_survives_a_lost_response_and_is_distinct_from_not_asked() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    assert_eq!(db.auto_summary_status("fixture", 9).unwrap().epoch, 0);
    let decline = db.set_auto_summary("fixture", "off", 0, 0, 10).unwrap();
    let retry = db.set_auto_summary("fixture", "off", 0, 0, 11).unwrap();
    assert_eq!((decline.epoch, decline.since), (1, 10));
    assert_eq!((retry.epoch, retry.since), (1, 10));
}

#[test]
fn model_selection_is_fenced_across_restarts_and_a_change_in_the_same_second() {
    let dir = crate::TestDir::new("vapor-summaries");
    let path = dir.join("vapor.db");
    let host = "fixture";
    let db = VaporStore::open(&path, host).unwrap();
    let selected = |epoch, model: &str, effort: &str| Settings {
        source: "all",
        daily: 20,
        turn: 2,
        expected_revision: Some(epoch),
        choice: Choice {
            model: model.into(),
            effort: effort.into(),
        },
    };
    let model = "claude-sonnet-4-6";
    assert!(
        db.configure_auto_summary(host, selected(0, "claude-opus-4-6", "low"), 9)
            .is_err()
    );
    assert!(
        db.configure_auto_summary(host, selected(0, model, "auto"), 9)
            .is_err()
    );
    let grant = db
        .configure_auto_summary(host, selected(0, model, "medium"), 10)
        .unwrap();
    assert!(grant.choice.accepts(model));
    assert!(!grant.choice.accepts("claude-sonnet-4-7"));
    assert_eq!(grant.epoch, 1);
    let stored = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query_cached(
            "SELECT source FROM automatic_summaries WHERE host='fixture'",
            &[],
        )
        .unwrap();
    assert_eq!(
        stored[0].get_string(0),
        "selected",
        "older clients must fail closed"
    );
    drop(db);
    let db = VaporStore::open(&path, host).unwrap();
    let after = db
        .configure_auto_summary(host, selected(1, model, "medium"), 11)
        .unwrap();
    assert_eq!(after.since, 10);
    assert_eq!(after.epoch, grant.epoch);
    assert_eq!(after.choice, grant.choice);
    let job = Work {
        host: host.into(),
        record: "example".into(),
        policy: after,
        attempts: 0,
        seq: 1,
        expires_at: u64::MAX,
    };
    db.note_summary(&job, SummaryResult::Published, 12).unwrap();
    db.note_summary(&job, SummaryResult::Model, 13).unwrap();
    let latest = db.auto_summary_status(host, 14).unwrap();
    assert_eq!(latest.last_generated_at_secs, 12);
    assert_eq!(latest.last_issue, "model");
    db.set_auto_summary(host, "off", 0, 0, 15).unwrap();
    db.configure_auto_summary(host, selected(2, model, "low"), 15)
        .unwrap();
    assert!(
        db.configure_auto_summary(host, selected(1, model, "medium"), 15)
            .is_err()
    );
    db.note_summary(&job, SummaryResult::Published, 16).unwrap();
    let latest = db.auto_summary_status(host, 16).unwrap();
    assert_eq!(latest.choice.effort, "low");
    assert_eq!(latest.last_generated_at_secs, 0);
    assert_eq!(latest.epoch, 3);
    assert_eq!(latest.since, 15);
}

#[test]
fn upgrading_a_legacy_grant_does_not_reset_its_eligibility() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    db.set_auto_summary("fixture", "claude", 20, 2, 5).unwrap();
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("DROP TABLE automatic_summary_options;")
        .unwrap();
    let old = db.auto_summary_status("fixture", 8).unwrap();
    assert_eq!(old.choice, Choice::default());
    assert_eq!(old.since, 5);
    let job = Work {
        host: "fixture".into(),
        record: "old".into(),
        policy: old,
        attempts: 0,
        seq: 1,
        expires_at: u64::MAX,
    };
    db.note_summary(&job, SummaryResult::Published, 10).unwrap();
    let updated = db.auto_summary_status("fixture", 11).unwrap();
    assert_eq!(updated.last_generated_at_secs, 10);
    assert_eq!(updated.since, 5);
    assert_eq!(updated.source, "claude");
}

#[test]
fn a_session_that_left_the_history_gets_no_reservation() {
    let host = "local-host";
    let db = VaporStore::open_in_memory(host).unwrap();
    let mut task = crate::tests::sample_task("task", "review", 12);
    task.host_id = Some(vapor_proto::HostId(host.into()));
    task.session_id = Some(vapor_proto::SessionId("wrapper".into()));
    db.upsert_task(&task).unwrap();
    let policy = db.set_auto_summary(host, "all", 20, 2, 10).unwrap();
    let grant = digest::request(&serde_json::json!({
        "session_id":"claude:0123456789abcdef01234567", "exchange_id":"e_0123456789abcdef01234567",
        "source_revision":"a".repeat(64), "context":"session_chapter_summaries",
        "retain":"local_summaries", "vendors":["claude"], "max_microfuel":2_000_000
    }))
    .unwrap();
    let approval = Approval {
        job: Work {
            host: host.into(),
            record: task.id.clone(),
            policy,
            attempts: 0,
            seq: 1,
            expires_at: u64::MAX,
        },
        binding: db.task_chapter_binding(host, &task.id).unwrap().unwrap(),
        session: grant.session_id.clone(),
    };
    let quote = db.summary_capacity(host, 12).unwrap();
    let model = ("claude-sonnet-4", "low");
    let result = db.reserve_summary((&approval, &grant), (1, 0), model, quote, 15, |h, sid| {
        assert_eq!((h, sid), (host, grant.session_id.as_str()));
        Ok(None::<()>)
    });
    assert!(matches!(result.unwrap(), Reserved::Refused("withdrawn")));
    assert!(!db.attempted_summary(host, &grant, 1, 0).unwrap());
    let status = db.auto_summary_status(host, 15).unwrap();
    assert_eq!(status.reserved_microfuel, 0);
}

#[test]
fn an_earlier_conversation_rechecks_once_unless_a_new_event_wakes_it_first() {
    let db = VaporStore::open_in_memory("fixture").unwrap();
    let host = "fixture";
    db.set_auto_summary(host, "all", 20, 2, 10).unwrap();
    let publish = || {
        db.inner.lock().unwrap().conn.execute_cached(
            "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
             VALUES('test','session.updated','state',11,11,'fixture','session/one','internal','{}')", &[]).unwrap();
    };
    let take = |at| db.next_summary(host, at).unwrap().unwrap();
    let wait = |at| assert!(db.next_summary(host, at).unwrap().is_none());
    publish();
    let first = take(11);
    db.finish_summary(&first, Progress::RecheckAt(31), 12)
        .unwrap();
    wait(13);
    publish();
    let replacement = take(14);
    assert!(replacement.seq > first.seq);
    assert_eq!(replacement.attempts, 0);
    db.finish_summary(&replacement, Progress::RecheckAt(31), 14)
        .unwrap();
    // The stale completion must not erase the replacement's last check.
    db.finish_summary(&first, Progress::Done, 15).unwrap();
    wait(30);
    let due = take(31);
    assert_eq!(due.seq, replacement.seq);
    assert_eq!(due.attempts, 0);
    db.finish_summary(&due, Progress::Done, 31).unwrap();
    wait(32);
    let start = db.set_auto_summary(host, "all", 20, 3, 32).unwrap();
    let changed = db.set_auto_summary(host, "claude", 20, 3, 32).unwrap();
    assert_ne!(start.revision(), changed.revision());
}
