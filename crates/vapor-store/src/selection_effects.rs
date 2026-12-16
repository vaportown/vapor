// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One local person's authorized disclosure. The irreversible boundary is the committed
//! transition to outcome_unknown, before any passage can leave for the authenticated wrapper.
use super::{
    SqliteConn, VaporStore,
    forum_quotes::{QuoteScope, TextCheck, scoped_quotes},
    normalize_device_hex16,
    session_views::checked_epoch,
};
use sha2::{Digest, Sha256};
use vapor_proto::selection_effects::*;

/// Captures the currently enrolled wrapper generation without storing a bearer or token ID.
pub type WrapperGeneration<'a> = dyn Fn(&str) -> Option<(String, SelectionPresence)> + 'a;

/// The precise candidate awaiting publication. Neither variant can start a new attempt.
pub enum SelectionOutput<'a> {
    Preview(&'a PrepareSelection, &'a SelectionPreview),
    Claim(&'a str, &'a SelectionPresence, &'a ClaimedSelection),
}

const REVIEW_SECS: u64 = 600;
const RECEIVER: &str = "SELECT s.incarnation,json_extract(t.record_json,'$.session_id'),json_extract(t.record_json,'$.pid'),
          json_extract(t.record_json,'$.provider'),json_extract(t.record_json,'$.model'),json_extract(t.record_json,'$.account_id')
         FROM _vapor_view_sources s JOIN core_tasks t ON t.id=s.task JOIN task_history_origins o ON o.task_rowid=t.rowid
         WHERE s.task=?1 AND s.project=?2 AND s.origin='h:'||?3 AND s.origin=o.origin AND s.live=1 AND t.deleted=0
           AND s.state IN ('working','waiting','idle')";
const ENTRY: &str = "SELECT project,quote,revision,task,incarnation,wrapper,pid,destination,receipt,phase,expires,generation,started IS NOT NULL,settled IS NOT NULL,
        m.fuel_grant,m.mark FROM _vapor_selection_effects e LEFT JOIN _vapor_selection_marks m USING(host,request)
        WHERE e.host=?1 AND e.request=?2";
const REFUSE: &str = "UPDATE _vapor_selection_effects SET phase='refused',settled=?3 WHERE host=?1 AND request=?2 AND phase IN ('queued','prepared')";
const REQUEST_DIGEST: &str =
    "SELECT args FROM _vapor_selection_effects WHERE host=?1 AND request=?2";
const PREPARE: &str = "INSERT INTO _vapor_selection_effects
                    (host,request,args,project,quote,revision,task,incarnation,wrapper,pid,destination,receipt,phase,expires,generation)
                    VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'p-'||lower(hex(randomblob(16))),'prepared',?12,?13)";
const QUEUE: &str =
    "UPDATE _vapor_selection_effects SET phase='queued',listed_at=?3 WHERE host=?1 AND request=?2";
const SETTLE: &str = "UPDATE _vapor_selection_effects SET phase=?3,settled=?4 WHERE host=?1 AND request=?2 AND started IS NOT NULL";

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Refusal {
    Unavailable,
    Conflict,
    Storage,
}

impl From<String> for Refusal {
    fn from(_: String) -> Self {
        Self::Storage
    }
}
type Result<T> = std::result::Result<T, Refusal>;

fn encoded<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| Refusal::Storage)
}
fn checked_text(s: &str, max: usize, check: &TextCheck<'_>) -> Result<bool> {
    Ok(identity_text(s, max) && super::scrub_text_secrets(s).1 == 0 && check(s)?)
}

// The host's canonical task IDs contain the generic bearer prefix. Registered values
// still apply to the complete identifier at this trusted metadata position.
fn checked_session_id(id: &str, check: &TextCheck<'_>) -> Result<bool> {
    if crate::scrub::is_host_task_id(id) {
        return Ok(check(id)?);
    }
    checked_text(id, 256, check)
}

#[derive(PartialEq)]
struct Receiver {
    incarnation: String,
    generation: String,
    wrapper: String,
    pid: u32,
    destination: SelectionDestination,
}

// Read a single primary key and the private incarnation from its original local creator.
// Never infer a receiver from a title, a matching wrapper alias, or an imported task.
fn receiver(
    tx: &SqliteConn,
    host: &str,
    project: &str,
    task: &str,
    check: &TextCheck<'_>,
    generation: &WrapperGeneration<'_>,
) -> Result<Receiver> {
    let rows = tx.query_cached(RECEIVER, &[task.into(), project.into(), host.into()])?;
    let row = rows.first().ok_or(Refusal::Unavailable)?;
    let wrapper = row.get_opt_string(1).ok_or(Refusal::Unavailable)?;
    let payer = row.get_opt_string(5).ok_or(Refusal::Unavailable)?;
    let model = row.get_opt_string(4);
    let pid = u32::try_from(row.get_u64(2))
        .ok()
        .filter(|v| *v > 0)
        .ok_or(Refusal::Unavailable)?;
    if let Some(value) = &model
        && !checked_text(value, 256, check)?
    {
        return Err(Refusal::Unavailable);
    }
    if !checked_session_id(task, check)?
        || !checked_text(&wrapper, 256, check)?
        || !checked_text(&payer, 256, check)?
    {
        return Err(Refusal::Unavailable);
    }
    let provider = match row.get_string(3).as_str() {
        "claude" => vapor_proto::ProviderKind::Claude,
        "codex" => vapor_proto::ProviderKind::Codex,
        "antigravity" => vapor_proto::ProviderKind::Antigravity,
        _ => return Err(Refusal::Unavailable),
    };
    let (generation, presence) = generation(&wrapper).ok_or(Refusal::Unavailable)?;
    if presence.session_id != task
        || presence.binding.pid != pid
        || presence.binding.child_pid == 0
        || presence.binding.provider != provider
        || presence.binding.payer != payer
    {
        return Err(Refusal::Unavailable);
    }
    Ok(Receiver {
        incarnation: row.get_string(0),
        generation,
        wrapper,
        pid,
        destination: SelectionDestination {
            task_id: task.to_owned(),
            provider,
            model,
            payer,
        },
    })
}

fn passage(
    tx: &SqliteConn,
    device: &str,
    host: &str,
    project: &str,
    source: &SelectionSource,
    check: &TextCheck<'_>,
) -> Result<String> {
    match source {
        SelectionSource::FieldForumQuote { quote_id, revision } => {
            let quote = scoped_quotes(
                tx,
                host,
                project,
                "",
                None,
                QuoteScope::Request(quote_id),
                check,
            )?
            .and_then(|mut page| page.items.pop())
            .filter(|q| q.selection.source_revision == *revision)
            .ok_or(Refusal::Unavailable)?;
            // The terminal must transmit the exact reviewed bytes. A selection that cannot fit its
            // one-line composer must be narrowed by the person, never truncated or rewritten.
            if inbox_line_with_limit(&quote.text, MAX_TYPED - PREFIX.len()) != quote.text
                || !check(&format!("{PREFIX}{}", quote.text))?
            {
                return Err(Refusal::Unavailable);
            }
            Ok(quote.text)
        }
        SelectionSource::ReviewedFuelMark {
            grant_id,
            mark_id,
            revision,
        } => {
            let reference = vapor_proto::fuel_views::FuelMarkReference {
                host_id: host.into(),
                project: project.into(),
                grant_id: grant_id.clone(),
                mark_id: mark_id.clone(),
                revision: revision.clone(),
            };
            for value in [host, project, grant_id, mark_id, revision] {
                if !check(value)? {
                    return Err(Refusal::Unavailable);
                }
            }
            let current =
                crate::fuel_views::resolve_mark_in_snapshot(tx, device, &reference, check)?
                    .ok_or(Refusal::Unavailable)?;
            let mark = current.mark;
            let line = format!(
                // spec[impl fuel.coverage.marked]
                "UTC [{},{}) {} microfuel ({} priced, {} unpriced)",
                mark.start_secs,
                current.end_secs,
                mark.measured_microfuel,
                mark.measured_passes,
                mark.unpriced_passes
            );
            if !check(&line)? || !check(&format!("{PREFIX}{line}"))? {
                return Err(Refusal::Unavailable);
            }
            Ok(line)
        }
    }
}

struct Entry {
    request: PrepareSelection,
    receiver: Receiver,
    receipt: String,
    phase: SelectionPhase,
    expires: u64,
    started: bool,
    settled: bool,
}

fn entry(tx: &SqliteConn, host: &str, id: &str) -> Result<Entry> {
    let rows = tx.query_cached(ENTRY, &[host.into(), id.into()])?;
    let r = rows.first().ok_or(Refusal::Unavailable)?;
    let destination = r.json(7).map_err(|_| Refusal::Storage)?;
    let phase = match r.get_string(9).as_str() {
        "prepared" => SelectionPhase::Prepared,
        "queued" => SelectionPhase::Queued,
        "outcome_unknown" => SelectionPhase::OutcomeUnknown,
        "delivered" => SelectionPhase::Delivered,
        "refused" => SelectionPhase::Refused,
        _ => return Err(Refusal::Storage),
    };
    Ok(Entry {
        request: PrepareSelection {
            host_id: host.to_owned(),
            project: r.get_string(0),
            request_id: id.to_owned(),
            source: match (r.get_string(1), r.get_opt_string(14), r.get_opt_string(15)) {
                (quote_id, None, None) if !quote_id.is_empty() => {
                    SelectionSource::FieldForumQuote {
                        quote_id,
                        revision: r.get_string(2),
                    }
                }
                (empty, Some(grant_id), Some(mark_id)) if empty.is_empty() => {
                    SelectionSource::ReviewedFuelMark {
                        grant_id,
                        mark_id,
                        revision: r.get_string(2),
                    }
                }
                _ => return Err(Refusal::Unavailable),
            },
            recipient: SelectionRecipient {
                task_id: r.get_string(3),
            },
        },
        receiver: Receiver {
            incarnation: r.get_string(4),
            generation: r.get_string(11),
            wrapper: r.get_string(5),
            pid: u32::try_from(r.get_u64(6)).map_err(|_| Refusal::Storage)?,
            destination,
        },
        receipt: r.get_string(8),
        phase,
        expires: r.get_u64(10),
        started: r.get_i64(12) != 0,
        settled: r.get_i64(13) != 0,
    })
}

impl Entry {
    fn current(
        &self,
        tx: &SqliteConn,
        device: &str,
        now: u64,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<String> {
        let r = &self.request;
        if now >= self.expires
            || self.receiver
                != receiver(
                    tx,
                    &r.host_id,
                    &r.project,
                    &r.recipient.task_id,
                    check,
                    generation,
                )?
        {
            return Err(Refusal::Unavailable);
        }
        passage(tx, device, &r.host_id, &r.project, &r.source, check)
    }
    fn status(&self) -> SelectionStatus {
        SelectionStatus {
            request_id: self.request.request_id.clone(),
            phase: self.phase,
        }
    }
}

fn refuse(tx: &SqliteConn, host: &str, id: &str, now: u64) -> Result<()> {
    tx.execute_cached(REFUSE, &[host.into(), id.into(), now.into()])?;
    Ok(())
}

pub(super) fn prune_listings(conn: &SqliteConn, now: u64) -> std::result::Result<(), String> {
    conn.execute_cached(
        "UPDATE _vapor_selection_effects SET listed_at=NULL WHERE listed_at<?1",
        &[now.saturating_sub(super::landings::INBOX_KEEP_SECS).into()],
    )?;
    Ok(())
}

const JOURNAL_GUARDS: &str = include_str!("selection_effects/guards.sql");

pub(super) fn migrate(conn: &SqliteConn) -> std::result::Result<(), String> {
    // The general inbox always has a readable, possibly empty, journal.
    conn.exec_batch(include_str!("selection_effects.sql"))?;
    guard_filled_journal(conn)
}

/// Installs the journal's guards once it holds a selection, as the first selection's
/// own transaction does.
pub(super) fn guard_filled_journal(conn: &SqliteConn) -> std::result::Result<(), String> {
    if journal_has_rows(conn)? {
        conn.exec_batch(JOURNAL_GUARDS)?;
    }
    Ok(())
}

/// Whether the journal holds any selection.
pub(super) fn journal_has_rows(conn: &SqliteConn) -> std::result::Result<bool, String> {
    Ok(!conn
        .query("SELECT 1 FROM _vapor_selection_effects LIMIT 1", &[])?
        .is_empty())
}

impl VaporStore {
    // A refusal may itself write a terminal receipt, so commit successful SQL on a logical
    // refusal. A storage error must roll back partial effects (including the general inbox ref).
    pub(super) fn selection_tx<T>(
        &self,
        host: &str,
        work: impl FnOnce(&SqliteConn, &str) -> Result<T>,
    ) -> Result<T> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let device = db.clock.device_hex16();
        if device != normalize_device_hex16(host) {
            return Err(Refusal::Unavailable);
        }
        db.conn.with_tx(|tx| {
            if !checked_epoch(tx)? {
                return Ok(Err(Refusal::Unavailable));
            }
            match work(tx, device) {
                Err(Refusal::Storage) => Err("selection storage unavailable".to_owned()),
                result => Ok(result),
            }
        })?
    }

    /// Read the original receipt, current source and current wrapper in one fresh snapshot
    /// after the write's commit. Refusing this return leaves its durable disposition alone.
    pub fn selection_output_current(
        &self,
        host: &str,
        output: SelectionOutput<'_>,
        now: u64,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<bool> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let device = db.clock.device_hex16();
        if device != normalize_device_hex16(host) {
            return Ok(false);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(false);
        }
        let request_id = match &output {
            SelectionOutput::Preview(r, _) => &r.request_id,
            SelectionOutput::Claim(_, _, issued) => &issued.request_id,
        };
        let e = match entry(&db.conn, host, request_id) {
            Err(Refusal::Unavailable) => return Ok(false),
            result => result?,
        };
        let expected = match output {
            SelectionOutput::Preview(r, p)
                if e.phase == SelectionPhase::Prepared
                    && e.request == *r
                    && e.receipt == p.receipt
                    && e.expires == p.expires_at
                    && e.receiver.destination == p.destination
                    && p.request_id == r.request_id =>
            {
                p.line.strip_prefix(PREFIX)
            }
            SelectionOutput::Claim(wrapper, presence, issued)
                if e.phase == SelectionPhase::OutcomeUnknown
                    && e.started
                    && !e.settled
                    && e.receiver.wrapper == wrapper
                    && e.request.recipient.task_id == presence.session_id
                    && issued.binding == presence.binding =>
            {
                Some(issued.passage.as_str())
            }
            _ => None,
        };
        let Some(expected) = expected else {
            return Ok(false);
        };
        match e.current(&db.conn, device, now, check, generation) {
            Ok(current) => Ok(current == expected),
            Err(Refusal::Unavailable) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn prepare_selection(
        &self,
        r: &PrepareSelection,
        now: u64,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<SelectionPreview> {
        self.selection_tx(&r.host_id, |tx, device| {
            if !request_id(&r.request_id) || !r.source.valid() || !checked_text(&r.project, 1024, check)? {
                return Err(Refusal::Unavailable);
            }
            let args = format!("{:x}", Sha256::digest(encoded(r)?.as_bytes()));
            let existing = tx.query_cached(
                REQUEST_DIGEST,
                &[r.host_id.as_str().into(), r.request_id.as_str().into()],
            )?;
            if let Some(row) = existing.first() {
                if row.get_string(0) != args {
                    return Err(Refusal::Conflict);
                }
            } else {
                let dest = receiver(
                    tx,
                    &r.host_id,
                    &r.project,
                    &r.recipient.task_id,
                    check,
                    generation,
                )?;
                passage(tx, device, &r.host_id, &r.project, &r.source, check)?;
                let (quote_id, revision) = match &r.source {
                    SelectionSource::FieldForumQuote {quote_id,revision} => (quote_id.as_str(), revision),
                    SelectionSource::ReviewedFuelMark {grant_id,mark_id,revision} => {
                        tx.execute_cached("INSERT INTO _vapor_selection_marks(host,request,fuel_grant,mark) VALUES(?1,?2,?3,?4)",
                            &[r.host_id.as_str().into(), r.request_id.as_str().into(), grant_id.as_str().into(), mark_id.as_str().into()])?;
                        ("", revision)
                    }
                };
                // The first admitted row and its source/witness guards commit together.
                // A competing writer cannot observe either half of this transaction.
                if tx
                    .query_cached(
                        "SELECT 1 FROM sqlite_schema WHERE name='selection_advanced'",
                        &[],
                    )?
                    .is_empty()
                {
                    tx.exec_batch(JOURNAL_GUARDS)?;
                }
                tx.execute_cached(
                    PREPARE,
                    &[
                        r.host_id.as_str().into(),
                        r.request_id.as_str().into(),
                        args.into(),
                        r.project.as_str().into(),
                        quote_id.into(),
                        revision.as_str().into(),
                        r.recipient.task_id.as_str().into(),
                        dest.incarnation.into(),
                        dest.wrapper.into(),
                        u64::from(dest.pid).into(),
                        encoded(&dest.destination)?.into(),
                        now.saturating_add(REVIEW_SECS).into(),
                        dest.generation.into(),
                    ],
                )?;
            }
            let e = entry(tx, &r.host_id, &r.request_id)?;
            if e.phase != SelectionPhase::Prepared {
                return Err(Refusal::Conflict);
            }
            let text = e.current(tx, device, now, check, generation)?;
            Ok(SelectionPreview {
                request_id: r.request_id.clone(),
                receipt: e.receipt,
                expires_at: e.expires,
                destination: e.receiver.destination,
                line: format!("{PREFIX}{text}"),
            })
        })
    }

    pub fn confirm_selection(
        &self,
        r: &ConfirmSelection,
        now: u64,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<SelectionStatus> {
        self.selection_tx(&r.host_id, |tx, device| {
            let mut e = entry(tx, &r.host_id, &r.request_id)?;
            if e.receipt != r.receipt {
                return Err(Refusal::Unavailable);
            }
            if e.phase == SelectionPhase::Prepared {
                match e.current(tx, device, now, check, generation) {
                    Ok(_) => {}
                    Err(Refusal::Unavailable) => {
                        refuse(tx, &r.host_id, &r.request_id, now)?;
                        e.phase = SelectionPhase::Refused;
                        return Ok(e.status());
                    }
                    Err(err) => return Err(err),
                }
                tx.execute_cached(
                    QUEUE,
                    &[
                        r.host_id.as_str().into(),
                        r.request_id.as_str().into(),
                        now.into(),
                    ],
                )?;
                prune_listings(tx, now)?;
                e.phase = SelectionPhase::Queued;
            }
            Ok(e.status())
        })
    }

    pub fn selection_status(
        &self,
        r: &SelectionKey,
        now: u64,
        cancel: bool,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<SelectionStatus> {
        self.selection_tx(&r.host_id, |tx, device| {
            let mut e = entry(tx, &r.host_id, &r.request_id)?;
            if matches!(e.phase, SelectionPhase::Prepared | SelectionPhase::Queued) {
                let current = if cancel {
                    Err(Refusal::Unavailable)
                } else {
                    e.current(tx, device, now, check, generation)
                };
                match current {
                    Err(Refusal::Unavailable) => {
                        refuse(tx, &r.host_id, &r.request_id, now)?;
                        e.phase = SelectionPhase::Refused;
                    }
                    Err(err) => return Err(err),
                    Ok(_) => {}
                }
            }
            Ok(e.status())
        })
    }

    /// The guarded wrapper has proved its current session and child. Return at most one
    /// permitted passage, after its irreversible claim has committed.
    pub fn receive_selection(
        &self,
        host: &str,
        wrapper: &str,
        presence: &SelectionPresence,
        now: u64,
        check: &TextCheck<'_>,
        generation: &WrapperGeneration<'_>,
    ) -> Result<Option<ClaimedSelection>> {
        self.selection_tx(host, |tx, device| {
            const NEXT: &str =
                "SELECT request FROM _vapor_selection_effects WHERE host=?1 AND wrapper=?2
                AND phase='queued' AND expires>?3 ORDER BY expires,request LIMIT 1";
            let waiting = tx.query_cached(NEXT, &[host.into(), wrapper.into(), now.into()])?;
            let Some(row) = waiting.first() else {
                return Ok(None);
            };
            let id = row.get_string(0);
            let effect = entry(tx, host, &id)?;
            let checked = effect.current(tx, device, now, check, generation);
            let passage = match checked {
                Ok(text) => text,
                Err(Refusal::Unavailable) => {
                    refuse(tx, host, &id, now)?;
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
            if effect.receiver.pid != presence.binding.pid
                || effect.request.recipient.task_id != presence.session_id
                || generation(wrapper)
                    .is_none_or(|(id, p)| id != effect.receiver.generation || p != *presence)
            {
                return Ok(None);
            }
            const CLAIM: &str =
                "UPDATE _vapor_selection_effects SET phase='outcome_unknown',started=?3
                WHERE host=?1 AND request=?2 AND phase='queued'";
            if tx.execute_cached(CLAIM, &[host.into(), id.as_str().into(), now.into()])? != 1 {
                return Err(Refusal::Storage);
            }
            Ok(Some(ClaimedSelection {
                request_id: id,
                binding: presence.binding.clone(),
                passage,
            }))
        })
    }

    pub fn settle_selection(
        &self,
        host: &str,
        wrapper: &str,
        r: &SettleSelection,
        now: u64,
        generation: &WrapperGeneration<'_>,
    ) -> Result<SelectionStatus> {
        self.selection_tx(host, |tx, _| {
            let mut e = entry(tx, host, &r.request_id)?;
            if !e.started
                || e.receiver.wrapper != wrapper
                || generation(wrapper).is_none_or(|(g, _)| g != e.receiver.generation)
            {
                return Err(Refusal::Unavailable);
            }
            let (value, phase) = match r.observation {
                WrapperObservation::Submitted => ("delivered", SelectionPhase::Delivered),
                WrapperObservation::Untyped => ("refused", SelectionPhase::Refused),
                WrapperObservation::Uncertain => {
                    ("outcome_unknown", SelectionPhase::OutcomeUnknown)
                }
            };
            if !e.settled && e.phase == SelectionPhase::OutcomeUnknown {
                tx.execute_cached(
                    SETTLE,
                    &[
                        host.into(),
                        r.request_id.as_str().into(),
                        value.into(),
                        now.into(),
                    ],
                )?;
                e.phase = phase;
            } else if e.phase != phase {
                return Err(Refusal::Conflict);
            }
            Ok(e.status())
        })
    }
}

#[cfg(test)]
mod tests;
