// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a person sends to a session, until its wrapper has typed it. The text is here only
//! until then. A receipt never has it.

use crate::{SqliteConn, VaporStore, normalize_device_hex16};
use sha2::{Digest, Sha256};
use vapor_proto::{
    selection_effects::{SelectionBinding, WrapperObservation, request_id},
    session_input::*,
};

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
const MAX_QUEUED: u64 = 8;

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

impl VaporStore {
    /// What a refusal has written, such as a receipt, is kept. An error of the database takes
    /// everything back. A daemon whose database file was replaced takes nothing, because the
    /// new file doesn't know what this one has typed already.
    fn input_tx<T>(&self, host: &str, work: impl FnOnce(&SqliteConn) -> Result<T>) -> Result<T> {
        if normalize_device_hex16(host) != self.device_hex16() {
            return Err(Refusal::Unavailable);
        }
        let db = self.lock();
        let res = db.conn.with_tx(|tx| {
            if !tx.file_current()? {
                return Ok(Err(Refusal::Unavailable));
            }
            match work(tx) {
                Err(Refusal::Storage) => Err("the database refused a session's input".to_owned()),
                result => Ok(result),
            }
        })?;
        self.record_commit();
        res
    }

    /// Retire undeliverable turns when a replacement first registers, even
    /// when it is busy or no one sends it another message.
    pub fn register_input_target(&self, target: &Target, now: u64) -> Result<()> {
        self.input_tx(target.subject.host_id.as_str(), |tx| {
            expire(tx, now)?;
            refuse_replaced(tx, &encoded(&target.subject)?, &encoded(target)?)
        })
    }

    pub fn queue_input(&self, send: &SendInput, now: u64) -> Result<Receipt> {
        if send.timing == Timing::Steer || send.steer_turn.is_some() {
            return Err(Refusal::Unavailable);
        }
        self.record_input(send, now, false)
            .map(|(receipt, _)| receipt)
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
        self.record_input(send, now, allowed)
    }

    /// Returns the receipt, and whether this call took a correction for delivery.
    fn record_input(
        &self,
        send: &SendInput,
        now: u64,
        allow_steer: bool,
    ) -> Result<(Receipt, bool)> {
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
        let digest = format!("{:x}", Sha256::digest(encoded(send)?));
        self.input_tx(host, |tx| {
            expire(tx, now)?;
            let rows = tx.query_cached(
                "SELECT digest,phase FROM _vapor_session_input WHERE host=?1 AND request=?2",
                &[host.into(), id.into()],
            )?;
            let mut taken = false;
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
                taken = allow_steer;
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
                tx.execute_cached(
                    "INSERT INTO _vapor_session_input(host,request,subject,target,digest,expires,phase,body)
                    VALUES(?1,?2,?3,?4,?5,?6,'queued',?7)",
                    &[
                        host.into(), id.into(), key.as_str().into(), target.as_str().into(),
                        digest.as_str().into(), (now + ttl).into(), send.text.as_str().into(),
                    ],
                )?;
                Phase::Queued
            };
            Ok((Receipt { request_id: id.into(), phase }, taken))
        })
    }

    /// A reply is tied to one uninterrupted idle prompt. Cancellation, expiry,
    /// and a committed claim keep their own outcome.
    pub fn refuse_interrupted_reply(&self, target: &Target, id: &str, now: u64) -> Result<()> {
        let host = target.subject.host_id.as_str();
        self.input_tx(host, |tx| {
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
        self.input_tx(host,|tx|{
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
    ) -> Result<Option<ClaimedInput>> {
        let host = target.subject.host_id.as_str();
        self.input_tx(host, |tx| {
            expire(tx, now)?;
            let subject = encoded(&target.subject)?;
            refuse_replaced(tx, &subject, &encoded(target)?)?;
            let rows = tx.query_cached(
                "SELECT request,body FROM _vapor_session_input
                 WHERE subject=?1 AND phase='queued' ORDER BY rowid LIMIT ?2",
                &[subject.as_str().into(), MAX_QUEUED.into()],
            )?;
            // A turn that can't be delivered must not hold up the next one.
            for row in rows {
                let id = row.get_string(0);
                // A turn that an older Vapor queued for a phone has no text here.
                let text = row.get_string(1);
                if !valid_text(&text) || !request_id(&id) || crate::scrub_text_secrets(&text).1 != 0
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
        self.input_tx(host, |tx| {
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
    use super::Refusal;
    use crate::VaporStore;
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

    // [sessions.open] The paired editor sends only the public fields. The host adds
    // the reviewed target before writing. Neither send gets its first response.
    #[test]
    fn paired_queue_and_steer_recover_after_both_replies_are_lost() {
        use serde_json::{Value, json};
        let example: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/paired-input.json"))
                .unwrap();
        let request = |name: &str| -> SendInput {
            let mut body = example[name]["send"].clone();
            body["target"] = json!(input().target);
            serde_json::from_value(body).unwrap()
        };
        let queue = request("queue");
        let steer = request("steer");
        let dir = crate::TestDir::new("paired-input");
        let path = dir.join("vapor.db");
        {
            let db = VaporStore::open(&path, "host").unwrap();
            db.queue_input(&queue, 10).unwrap();
            assert!(db.reserve_steer(&steer, true, 10).unwrap().1);
        }
        let db = VaporStore::open(&path, "host").unwrap();
        let status = |send: &SendInput, now| {
            let key = InputKey {
                subject: send.target.subject.clone(),
                request_id: send.request_id.clone(),
            };
            db.input_status(&key, now, false).unwrap()
        };
        let queued = status(&queue, 11);
        let steering = status(&steer, 11);
        assert_eq!(json!(queued), example["queue"]["recovered"]);
        assert_eq!(json!(steering), example["steer"]["recovered"]);
        assert_eq!(db.queue_input(&queue, 12).unwrap(), queued);
        assert_eq!(
            db.reserve_steer(&steer, true, 12).unwrap(),
            (steering, false)
        );

        let mut edited = queue.clone();
        edited.text = edited.text.replace("  ", " ");
        assert_eq!(db.queue_input(&edited, 12), Err(Refusal::Conflict));
        let mut changed = steer.clone();
        changed.timing = Timing::Queue;
        changed.steer_turn = None;
        assert_eq!(db.queue_input(&changed, 12), Err(Refusal::Conflict));
        let claim = || db.claim_input(&queue.target, &receiver(), 13).unwrap();
        let only = claim().unwrap();
        assert_eq!(only.request_id, queue.request_id);
        assert_eq!(only.text, queue.text);
        assert!(claim().is_none());
        for (name, send) in [("steer", &steer), ("queue", &queue)] {
            let done = SettleInput {
                request_id: send.request_id.clone(),
                observation: WrapperObservation::Submitted,
            };
            db.settle_input(&send.target, &done).unwrap();
            assert_eq!(json!(status(send, 14)), example[name]["confirmed"]);
        }
    }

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
            db.claim_input(&send.target, &receiver(), 12)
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
    fn a_daemon_whose_database_file_was_replaced_takes_no_input() {
        let dir = crate::TestDir::new("vapor-input-replaced");
        let path = dir.join("vapor.db");
        let db = VaporStore::open(&path, "host").unwrap();
        db.queue_input(&input(), 5).unwrap();
        std::fs::rename(&path, dir.join("before.db")).unwrap();
        drop(VaporStore::open(&path, "host").unwrap());
        let claim = db.claim_input(&input().target, &receiver(), 6);
        assert!(matches!(claim, Err(Refusal::Unavailable)));
    }

    // An older Vapor queued turns for a phone without their text.
    #[test]
    fn a_turn_without_text_is_refused_and_does_not_hold_up_the_next() {
        let db = VaporStore::open_in_memory("host").unwrap();
        let first = input();
        let next = SendInput {
            request_id: "b".repeat(32),
            text: "Follow up".into(),
            ..first.clone()
        };
        db.queue_input(&first, 5).unwrap();
        {
            let guard = db.inner.lock().unwrap();
            guard
                .conn
                .exec_batch("UPDATE _vapor_session_input SET body=''")
                .unwrap();
        }
        db.queue_input(&next, 5).unwrap();
        let claim = db.claim_input(&first.target, &receiver(), 6).unwrap();
        assert_eq!(claim.map(|c| c.request_id), Some(next.request_id.clone()));
        let key = InputKey {
            subject: first.target.subject,
            request_id: first.request_id,
        };
        assert_eq!(
            db.input_status(&key, 7, false).unwrap().phase,
            Phase::Refused
        );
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
                .claim_input(&fresh.target, &receiver(), 7)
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
        assert!(db.claim_input(&other.target, &b, 6).unwrap().is_none());
        other = send.clone();
        other.text.push('s');
        assert_eq!(db.queue_input(&other, 6), Err(Refusal::Conflict));
        let line = db.claim_input(&send.target, &b, 7).unwrap().unwrap();
        assert_eq!(line.text, send.text);
        assert_eq!(
            db.queue_input(&send, 8).unwrap().phase,
            Phase::OutcomeUnknown
        );
        assert!(db.claim_input(&send.target, &b, 8).unwrap().is_none());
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
            assert!(db.claim_input(&changed, &b, now).unwrap().is_none());
            assert!(db.claim_input(&send.target, &b, now).unwrap().is_none());
            assert_eq!(db.input_status(&key, now, false).unwrap().phase, phase);
        }
    }
}
