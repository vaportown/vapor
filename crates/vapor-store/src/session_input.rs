// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Host-only receipts. The body lives in the queue only until withdrawal or the
//! irreversible claim. No prompt enters task metadata, sync, or a receipt.

use crate::{SqliteConn, VaporStore, forum_quotes::TextCheck, selection_effects::Refusal};
use sha2::{Digest, Sha256};
use vapor_proto::{
    selection_effects::{SelectionBinding, WrapperObservation, request_id},
    session_input::*,
};

type Result<T> = std::result::Result<T, Refusal>;
const MAX_QUEUED: u64 = 8;

pub(super) fn migrate(conn: &SqliteConn) -> std::result::Result<(), String> {
    conn.exec_batch(
        "CREATE TABLE IF NOT EXISTS _vapor_session_input(
        host TEXT NOT NULL, request TEXT NOT NULL, subject TEXT NOT NULL,
        target TEXT NOT NULL, digest TEXT NOT NULL, expires INTEGER NOT NULL,
        phase TEXT NOT NULL, body TEXT, UNIQUE(host,request),
        CHECK ((phase='queued')=(body IS NOT NULL)));
        CREATE INDEX IF NOT EXISTS input_waiting ON _vapor_session_input(subject)
        WHERE phase='queued';",
    )
}

fn encoded(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| Refusal::Storage)
}

fn phase_of(value: &str) -> Result<Phase> {
    match value {
        "queued" => Ok(Phase::Queued),
        "submitted" => Ok(Phase::Submitted),
        "unknown" => Ok(Phase::OutcomeUnknown),
        "refused" => Ok(Phase::Refused),
        "cancelled" => Ok(Phase::Cancelled),
        "expired" => Ok(Phase::Expired),
        _ => Err(Refusal::Storage),
    }
}

fn expire(tx: &SqliteConn, now: u64) -> Result<()> {
    tx.execute_cached(
        "UPDATE _vapor_session_input SET body=NULL, phase='expired'
        WHERE phase='queued' AND expires<=?1",
        &[now.into()],
    )?;
    Ok(())
}
fn finish(tx: &SqliteConn, host: &str, id: &str, phase: &str) -> Result<()> {
    if tx.execute_cached(
        "UPDATE _vapor_session_input SET body=NULL,phase=?3
      WHERE host=?1 AND request=?2 AND phase='queued'",
        &[host.into(), id.into(), phase.into()],
    )? != 1
    {
        return Err(Refusal::Conflict);
    }
    Ok(())
}

// A fresh wrapper generation cannot inherit a previous child's turns.
fn refuse_replaced(tx: &SqliteConn, subject: &str, target: &str) -> Result<()> {
    tx.execute_cached(
        "UPDATE _vapor_session_input SET phase='refused',body=NULL
         WHERE subject=?1 AND phase='queued' AND target<>?2",
        &[subject.into(), target.into()],
    )?;
    Ok(())
}

// spec[ref session.commands.durable+2]
impl VaporStore {
    /// Retire undeliverable turns when a replacement first registers, even
    /// when it is busy or no one sends it another message.
    pub fn register_input_target(&self, target: &Target, now: u64) -> Result<()> {
        self.selection_tx(target.subject.host_id.as_str(), |tx, _| {
            expire(tx, now)?;
            refuse_replaced(tx, &encoded(&target.subject)?, &encoded(target)?)
        })
    }

    pub fn queue_input(&self, send: &SendInput, now: u64) -> Result<Receipt> {
        self.queue_input_with_predecessors(send, now)
            .map(|(receipt, _)| receipt)
    }

    /// Return earlier pending IDs only on a fresh enqueue. The active
    /// wrapper can retain consent for this bounded queue without keeping
    /// any prompt text or changing consent when a caller replays a send.
    pub fn queue_input_with_predecessors(
        &self,
        send: &SendInput,
        now: u64,
    ) -> Result<(Receipt, Option<Vec<String>>)> {
        if send.timing == Timing::Steer || send.steer_turn.is_some() {
            return Err(Refusal::Unavailable);
        }
        self.record_input(send, now, false, None)
    }

    /// Reserve exactly one delivery attempt. Only the digest and receipt
    /// persist. A correction can never be claimed by a later idle prompt.
    pub fn reserve_steer(
        &self,
        send: &SendInput,
        allowed: bool,
        now: u64,
    ) -> Result<(Receipt, bool)> {
        if send.timing != Timing::Steer || !send.steer_turn.as_deref().is_some_and(request_id) {
            return Err(Refusal::Unavailable);
        }
        self.record_input(send, now, allowed, None)
            .map(|(receipt, fresh)| (receipt, fresh.is_some()))
    }

    /// A phone's queued text stays in the enrolled wrapper's grant, never in
    /// the database. Older or local-only readers reject the empty placeholder.
    /// Binding the digest to this grant prevents a known local ID from becoming
    /// a phone receipt (or the reverse).
    pub fn reserve_paired_input(
        &self,
        send: &SendInput,
        grant: &str,
        now: u64,
        allow_steer: bool,
    ) -> Result<(Receipt, Option<Vec<String>>)> {
        if !vapor_proto::session_views::opaque_id(grant, "i-")
            || match send.timing {
                Timing::Steer => !send.steer_turn.as_deref().is_some_and(request_id),
                _ => send.steer_turn.is_some(),
            }
        {
            return Err(Refusal::Unavailable);
        }
        self.record_input(send, now, allow_steer, Some(grant))
    }

    fn record_input(
        &self,
        send: &SendInput,
        now: u64,
        allow_steer: bool,
        grant: Option<&str>,
    ) -> Result<(Receipt, Option<Vec<String>>)> {
        let subject = &send.target.subject;
        let host = subject.host_id.as_str();
        let id = send.request_id.as_str();
        if !request_id(id)
            || !subject.valid()
            || !request_id(&send.target.instance)
            || !request_id(&send.target.generation)
            || !valid_text(&send.text)
            || crate::scrub_text_secrets(&send.text).1 != 0
        {
            return Err(Refusal::Unavailable);
        }
        let (body, material) = match grant {
            Some(grant) => ("", encoded(&("paired-session-input-v1", grant, send))?),
            None => (send.text.as_str(), encoded(send)?),
        };
        let digest = format!("{:x}", Sha256::digest(material));
        self.selection_tx(host, |tx, _| {
            expire(tx, now)?;
            let rows = tx.query_cached(
                "SELECT digest,phase FROM _vapor_session_input WHERE host=?1 AND request=?2",
                &[host.into(), id.into()],
            )?;
            let mut previous = None;
            let phase = if let Some(row) = rows.first() {
                if row.get_string(0) != digest {
                    return Err(Refusal::Conflict);
                }
                phase_of(&row.get_string(1))?
            } else if send.timing == Timing::Steer {
                let phase = if allow_steer { "unknown" } else { "refused" };
                tx.execute_cached(
                    "INSERT INTO _vapor_session_input(host,request,subject,target,digest,expires,phase)
                     VALUES(?1,?2,?3,?4,?5,?6,?7)",
                    &[host.into(), id.into(), encoded(subject)?.as_str().into(), encoded(&send.target)?.as_str().into(),
                      digest.as_str().into(), now.into(), phase.into()],
                )?;
                previous = allow_steer.then(Vec::new);
                phase_of(phase)?
            } else {
                let key = encoded(subject)?;
                let target = encoded(&send.target)?;
                refuse_replaced(tx, &key, &target)?;
                let ttl = match send.timing {
                    Timing::Queue => 3600,
                    Timing::Reply => 15,
                    Timing::Steer => return Err(Refusal::Unavailable),
                };
                let waiting = tx.query_cached(
                    "SELECT request FROM _vapor_session_input WHERE subject=?1 AND phase='queued' LIMIT ?2",
                    &[key.as_str().into(), MAX_QUEUED.into()],
                )?;
                if waiting.len() as u64 >= MAX_QUEUED
                    || (!waiting.is_empty() && send.timing == Timing::Reply)
                {
                    return Err(Refusal::Conflict);
                }
                previous = Some(waiting.iter().map(|row| row.get_string(0)).collect());
                tx.execute_cached(
                    "INSERT INTO _vapor_session_input(host,request,subject,target,digest,expires,phase,body)
                    VALUES(?1,?2,?3,?4,?5,?6,'queued',?7)",
                    &[
                        host.into(), id.into(), key.as_str().into(), target.as_str().into(),
                        digest.as_str().into(), (now + ttl).into(), body.into(),
                    ],
                )?;
                Phase::Queued
            };
            Ok((Receipt { request_id: id.into(), phase }, previous))
        })
    }

    /// A reply is tied to one uninterrupted idle prompt. Cancellation, expiry,
    /// and a committed claim keep their own outcome.
    pub fn refuse_interrupted_reply(&self, target: &Target, id: &str, now: u64) -> Result<()> {
        let host = target.subject.host_id.as_str();
        self.selection_tx(host, |tx, _| {
            expire(tx, now)?;
            tx.execute_cached(
                "UPDATE _vapor_session_input SET phase='refused',body=NULL
                 WHERE host=?1 AND request=?2 AND target=?3 AND phase='queued'",
                &[host.into(), id.into(), encoded(target)?.as_str().into()],
            )?;
            Ok(())
        })
    }

    pub fn input_status(&self, key: &InputKey, now: u64, cancel: bool) -> Result<Receipt> {
        let host = key.subject.host_id.as_str();
        let id = key.request_id.as_str();
        self.selection_tx(host,|tx,_|{
            expire(tx,now)?;
            let rows=tx.query_cached("SELECT phase FROM _vapor_session_input WHERE host=?1 AND request=?2 AND subject=?3",
                &[host.into(),id.into(),encoded(&key.subject)?.as_str().into()])?;
            let mut phase=phase_of(&rows.first().ok_or(Refusal::Unavailable)?.get_string(0))?;
            if cancel && phase==Phase::Queued {
                finish(tx,host,id,"cancelled")?;
                phase=Phase::Cancelled;
            }
            Ok(Receipt{request_id:id.into(),phase})
        })
    }

    /// Only invoked for a currently enrolled receiver at an empty, idle composer.
    /// Commit before the wrapper can see text. No timeout can grant a second claim.
    pub fn claim_input(
        &self,
        target: &Target,
        binding: &SelectionBinding,
        now: u64,
        check: &TextCheck<'_>,
    ) -> Result<Option<ClaimedInput>> {
        self.claim_input_with_paired(target, binding, now, check, &|_| None)
    }

    /// The wrapper must reauthorize each private draft directly before this
    /// handoff. A lost or revoked grant cannot be reconstructed from a receipt.
    pub fn claim_input_with_paired(
        &self,
        target: &Target,
        binding: &SelectionBinding,
        now: u64,
        check: &TextCheck<'_>,
        resolve: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<ClaimedInput>> {
        let host = target.subject.host_id.as_str();
        self.selection_tx(host, |tx, _| {
            expire(tx, now)?;
            let subject = encoded(&target.subject)?;
            refuse_replaced(tx, &subject, &encoded(target)?)?;
            let rows = tx.query_cached(
                "SELECT request,body FROM _vapor_session_input
                 WHERE subject=?1 AND phase='queued' ORDER BY rowid LIMIT ?2",
                &[subject.as_str().into(), MAX_QUEUED.into()],
            )?;
            // Reject inaccessible quotes without losing the next eligible turn.
            for row in rows {
                let id = row.get_string(0);
                let mut text = row.get_string(1);
                if text.is_empty() {
                    text = resolve(&id).unwrap_or_default();
                }
                if !valid_text(&text)
                    || !request_id(&id)
                    || !check(&text)?
                    || crate::scrub_text_secrets(&text).1 != 0
                {
                    finish(tx, host, &id, "refused")?;
                    continue;
                }
                finish(tx, host, &id, "unknown")?;
                return Ok(Some(ClaimedInput {
                    request_id: id,
                    instance: target.instance.clone(),
                    binding: binding.clone(),
                    steer_turn: None,
                    text,
                }));
            }
            Ok(None)
        })
    }

    pub fn settle_input(&self, target: &Target, done: &SettleInput) -> Result<Receipt> {
        let host = target.subject.host_id.as_str();
        let id = done.request_id.as_str();
        self.selection_tx(host, |tx, _| {
            let rows = tx.query_cached(
                "SELECT phase FROM _vapor_session_input WHERE host=?1 AND request=?2 AND target=?3",
                &[host.into(), id.into(), encoded(target)?.as_str().into()],
            )?;
            let before = rows.first().ok_or(Refusal::Unavailable)?.get_string(0);
            let after = match done.observation {
                WrapperObservation::Submitted => "submitted",
                WrapperObservation::Untyped => "refused",
                WrapperObservation::Uncertain => "unknown",
            };
            if before == "unknown" && before != after {
                tx.execute_cached(
                    "UPDATE _vapor_session_input SET phase=?3 WHERE host=?1 AND request=?2",
                    &[host.into(), id.into(), after.into()],
                )?;
            } else if before != after || before == "refused" {
                return Err(Refusal::Conflict);
            }
            Ok(Receipt {
                request_id: id.into(),
                phase: phase_of(after)?,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{VaporStore, selection_effects::Refusal};
    use vapor_proto::{
        ProviderKind,
        selection_effects::{SelectionBinding, WrapperObservation},
        session_approval::Subject,
        session_input::*,
    };
    fn input() -> SendInput {
        SendInput {
            target: Target {
                subject: Subject {
                    host_id: "host".into(),
                    task_id: "selected".into(),
                    created_at_secs: 1,
                    session_id: "second".into(),
                },
                instance: "1".repeat(32),
                generation: "2".repeat(32),
            },
            request_id: "a".repeat(32),
            prompt_revision: 1,
            timing: Timing::Queue,
            steer_turn: None,
            text: "Keep  both examples".into(),
        }
    }

    fn receiver() -> SelectionBinding {
        SelectionBinding {
            pid: 2,
            child_pid: 3,
            provider: ProviderKind::Codex,
            payer: "codex:test".into(),
        }
    }

    // spec[verify session.live.steer]
    #[test]
    fn steering_never_enters_the_queue_and_cannot_replay() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let mut send = input();
        send.timing = Timing::Steer;
        send.steer_turn = Some("5".repeat(32));
        assert!(db.queue_input(&send, 10).is_err());
        let (receipt, first) = db.reserve_steer(&send, true, 10).unwrap();
        assert!(first);
        assert_eq!(receipt.phase, Phase::OutcomeUnknown);
        assert_eq!(db.reserve_steer(&send, true, 11).unwrap(), (receipt, false));
        assert!(
            db.claim_input(&send.target, &receiver(), 12, &|_| Ok(true))
                .unwrap()
                .is_none()
        );
        let done = SettleInput {
            request_id: send.request_id.clone(),
            observation: WrapperObservation::Submitted,
        };
        let accepted = db.settle_input(&send.target, &done).unwrap();
        assert_eq!(accepted.phase, Phase::Submitted);
        assert_eq!(
            db.reserve_steer(&send, false, 13).unwrap(),
            (accepted, false)
        );
        send.steer_turn = Some("6".repeat(32));
        assert!(db.reserve_steer(&send, true, 14).is_err());
        send.request_id = "b".repeat(32);
        let (receipt, first) = db.reserve_steer(&send, false, 15).unwrap();
        assert!(!first);
        assert_eq!(receipt.phase, Phase::Refused);
        assert_eq!(db.reserve_steer(&send, true, 16).unwrap(), (receipt, false));
    }

    #[test]
    fn a_private_placeholder_neither_discloses_the_draft_nor_grants_a_local_replay() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let send = input();
        let grant = format!("i-{}", "1".repeat(32));
        let other = format!("i-{}", "2".repeat(32));
        let (queued, first) = db.reserve_paired_input(&send, &grant, 10, false).unwrap();
        assert_eq!(queued.phase, Phase::Queued);
        assert!(first.is_some());
        assert!(
            db.reserve_paired_input(&send, &grant, 11, false)
                .unwrap()
                .1
                .is_none()
        );
        assert!(db.reserve_paired_input(&send, &other, 11, false).is_err());
        assert!(db.queue_input(&send, 11).is_err());
        {
            let guard = db.inner.lock().unwrap();
            let rows = guard
                .conn
                .query("SELECT body FROM _vapor_session_input", &[])
                .unwrap();
            assert_eq!(rows[0].get_string(0), "");
        }
        assert!(
            db.claim_input(&send.target, &receiver(), 12, &|_| Ok(true))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.input_status(
                &InputKey {
                    subject: send.target.subject,
                    request_id: send.request_id
                },
                12,
                false
            )
            .unwrap()
            .phase,
            Phase::Refused
        );
    }

    #[test]
    fn withdrawn_quote_does_not_strand_the_next_queued_turn() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let first = input();
        let next = SendInput {
            request_id: "b".repeat(32),
            text: "Follow up".into(),
            ..first.clone()
        };
        db.queue_input(&first, 5).unwrap();
        db.queue_input(&next, 5).unwrap();
        let claim = db
            .claim_input(&first.target, &receiver(), 6, &|s| Ok(s != first.text))
            .unwrap();
        assert_eq!(
            claim.as_ref().map(|c| &c.request_id),
            Some(&next.request_id)
        );
        assert_eq!(db.queue_input(&first, 7).unwrap().phase, Phase::Refused);
        assert_eq!(
            db.queue_input(&next, 7).unwrap().phase,
            Phase::OutcomeUnknown
        );
    }

    #[test]
    fn replacement_can_reply_without_inheriting_the_previous_turn() {
        for restart in [true, false] {
            let db = VaporStore::open_in_memory("host").unwrap();
            let previous = SendInput {
                timing: Timing::Reply,
                ..input()
            };
            let mut fresh = SendInput {
                request_id: "b".repeat(32),
                ..previous.clone()
            };
            fresh.target.generation = "3".repeat(32);
            if restart {
                fresh.target.instance = "4".repeat(32);
            }
            db.queue_input(&previous, 5).unwrap();
            assert_eq!(db.queue_input(&fresh, 6).unwrap().phase, Phase::Queued);
            assert_eq!(db.queue_input(&previous, 6).unwrap().phase, Phase::Refused);
            let claim = db
                .claim_input(&fresh.target, &receiver(), 7, &|_| Ok(true))
                .unwrap()
                .unwrap();
            assert_eq!(claim.request_id, fresh.request_id);
        }
    }

    #[test]
    fn no_second_submission_after_a_lost_response_or_changed_target() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let send = input();
        let key = InputKey {
            subject: send.target.subject.clone(),
            request_id: send.request_id.clone(),
        };
        let b = receiver();
        assert_eq!(db.queue_input(&send, 5).unwrap().phase, Phase::Queued);
        assert_eq!(db.queue_input(&send, 6).unwrap().phase, Phase::Queued);
        let mut other = send.clone();
        other.target.subject.session_id = "first".into();
        assert_eq!(db.queue_input(&other, 6), Err(Refusal::Conflict));
        assert!(
            db.claim_input(&other.target, &b, 6, &|_| Ok(true))
                .unwrap()
                .is_none()
        );
        other = send.clone();
        other.text.push('s');
        assert_eq!(db.queue_input(&other, 6), Err(Refusal::Conflict));
        let line = db
            .claim_input(&send.target, &b, 7, &|_| Ok(true))
            .unwrap()
            .unwrap();
        assert_eq!(line.text, send.text);
        assert_eq!(
            db.queue_input(&send, 8).unwrap().phase,
            Phase::OutcomeUnknown
        );
        assert!(
            db.claim_input(&send.target, &b, 8, &|_| Ok(true))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.input_status(&key, 8, true).unwrap().phase,
            Phase::OutcomeUnknown
        );
        let s = SettleInput {
            request_id: key.request_id.clone(),
            observation: WrapperObservation::Submitted,
        };
        assert_eq!(
            db.settle_input(&send.target, &s).unwrap().phase,
            Phase::Submitted
        );
        assert_eq!(db.queue_input(&send, 9).unwrap().phase, Phase::Submitted);
        assert_eq!(
            db.settle_input(&send.target, &s).unwrap().phase,
            Phase::Submitted
        );
        assert_eq!(
            db.input_status(&key, 10, false).unwrap().phase,
            Phase::Submitted
        );
    }
    #[test]
    fn cancelling_expiry_or_a_replaced_child_prevents_delivery() {
        for (cancel, now, phase) in [
            (true, 6, Phase::Cancelled),
            (false, 7205, Phase::Expired),
            (false, 6, Phase::Refused),
        ] {
            let db = VaporStore::open_in_memory("host").unwrap();
            let send = input();
            let key = InputKey {
                subject: send.target.subject.clone(),
                request_id: send.request_id.clone(),
            };
            let b = receiver();
            db.queue_input(&send, 5).unwrap();
            if cancel {
                db.input_status(&key, now, true).unwrap();
            }
            let mut changed = send.target.clone();
            changed.generation = "f".repeat(32);
            assert!(
                db.claim_input(&changed, &b, now, &|_| Ok(true))
                    .unwrap()
                    .is_none()
            );
            assert!(
                db.claim_input(&send.target, &b, now, &|_| Ok(true))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(db.input_status(&key, now, false).unwrap().phase, phase);
        }
    }
}
