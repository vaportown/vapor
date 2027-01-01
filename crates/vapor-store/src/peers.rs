// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] A question and each of its replies keep their own
//! delivery receipts, even when one turn carries several messages.

use crate::{
    VaporStore,
    landings::InboxPut,
    shepherd::InboxMessageMeta,
    sqlite_ffi::{SqlRow, SqlVal, SqliteConn},
};
use vapor_proto::{
    InboxMessage, InboxSettle, MessageBatch, MessageDelivery, MessageDeliveryMode,
    MessageResolution, MessageStatus, MessageUntil,
};

pub const ADDRESS_USED: &str = "This reply address is in use. Choose a new correlation ID.";
pub const WORK_CHANGED: &str = "The work changed. Read it again before sending.";
pub const QUESTION_GONE: &str = "The question is no longer available.";

/// Use the same wait for the sender's reminder and the recipient's backlog.
pub const DELAYED_SECS: u64 = 30 * 60;

/// [sessions.open] Automatic close and delivery must agree about which
/// questions can produce a warning, including after a reset or reply.
pub(crate) fn first_unclaimed(
    conn: &SqliteConn,
    wrapper: &str,
    now: u64,
    min_age: u64,
) -> Result<Option<String>, String> {
    let Some(before) = now.checked_sub(min_age) else {
        return Ok(None);
    };
    let rows = conn.query_cached(
        "SELECT w.message FROM peer_waits w
         JOIN session_inbox_meta m ON m.message_id=w.message
         JOIN session_inbox i ON i.id=w.message
         WHERE w.sender=?1 AND w.created BETWEEN ?2 AND ?3
           AND m.from_session=w.sender AND m.correlation_id IS NOT NULL
           AND i.state='queued' AND i.claimed_at IS NULL AND i.outcome IS NULL
           AND NOT EXISTS (SELECT 1 FROM session_inbox_meta r WHERE r.reply_to_id=w.message)
         ORDER BY w.created,w.message LIMIT 1",
        &[
            wrapper.into(),
            now.saturating_sub(crate::landings::INBOX_KEEP_SECS).into(),
            before.into(),
        ],
    )?;
    Ok(rows
        .first()
        .and_then(|row| row.get_opt_string(0))
        .filter(|id| vapor_proto::valid_peer_message_id(id)))
}

/// The caller holds the live sender's delivery reservation for the claim transaction.
pub struct Sender<'a> {
    pub record: &'a str,
    pub line: fn(&str) -> String,
}

impl Sender<'_> {
    /// [sessions.open] The original stays in its recipient's queue. A reset
    /// closes its reply address, and a lost claim keeps its first timestamp.
    pub(crate) fn unclaimed(
        self,
        conn: &SqliteConn,
        wrapper: &str,
        now: u64,
    ) -> Result<Option<InboxMessage>, String> {
        let Some(original) = first_unclaimed(conn, wrapper, now, DELAYED_SECS)? else {
            return Ok(None);
        };
        if crate::missions::rests(conn, self.record, now)? {
            return Ok(None);
        }
        conn.execute_cached(
            "DELETE FROM peer_waits WHERE message=?1",
            &[original.as_str().into()],
        )?;
        let id = format!("unclaimed/{original}");
        let text = (self.line)(&original);
        // Settlement replaces the outcome. If the response is lost, the
        // ordinary stale check retires this notice instead of offering it twice.
        conn.execute_cached(
            "INSERT INTO session_inbox(id,session,wrapper_session,text,source,state,created,claimed_at,outcome)
             VALUES(?1,?2,?3,?4,'unclaimed','claimed',?5,?5,?6)",
            &[id.as_str().into(), self.record.into(), wrapper.into(), text.as_str().into(),
              now.into(), crate::landings::INBOX_STALE.into()],
        )?;
        Ok(Some(InboxMessage::simple(id, text)))
    }
}

/// What the daemon authorized before acquiring the delivery lock.
pub enum Condition {
    Merged(String),
    Work {
        id: u64,
        revision: u64,
    },
    /// Inherit the condition of the message addressed to this record.
    Reply {
        recipient: String,
    },
}

fn resolution(value: &str) -> Option<MessageResolution> {
    match value {
        "merged" => Some(MessageResolution::Merged),
        "finished" => Some(MessageResolution::Finished),
        "cancelled" => Some(MessageResolution::Cancelled),
        _ => None,
    }
}

/// Reset closes the sender's return address. Keep the original record and
/// show the request without its now unusable command, including on a reread.
pub(crate) fn visible_text(text: &str, address_closed: bool) -> String {
    if address_closed
        && let Some((label, body)) = text.split_once(']')
        && let Some((from, _)) = label.split_once(" | reply: vapor msg reply ")
    {
        return format!("{from}]{body}");
    }
    text.to_owned()
}

/// Check the evidence again in the transaction that queues the line. A
/// reply may follow a merge even after the original watch has gone away.
pub(crate) fn attach(
    conn: &SqliteConn,
    host: &str,
    put: &InboxPut<'_>,
    meta: &InboxMessageMeta,
    condition: &Condition,
    now: u64,
) -> Result<Option<MessageResolution>, String> {
    let id = put.id;
    let mut resolved_at = now;
    let done = match condition {
        Condition::Merged(url) => {
            let args = [id.into(), host.into(), url.as_str().into()];
            conn.execute_cached(
                "INSERT INTO peer_conditions(message,host,url) VALUES(?1,?2,?3)",
                &args,
            )?;
            // A new watch can replace the completed one. Preserve the
            // original time so repeated sends cannot extend retention.
            let merged = conn.query_cached(
                "SELECT ?3 FROM peer_merges WHERE host=?1 AND url=?2
                 UNION ALL SELECT resolved_at FROM peer_conditions
                 WHERE host=?1 AND url=?2 AND resolution='merged' AND resolved_at>=?4 LIMIT 1",
                &[
                    host.into(),
                    url.as_str().into(),
                    now.into(),
                    now.saturating_sub(crate::landings::INBOX_KEEP_SECS).into(),
                ],
            )?;
            merged.first().map(|row| {
                resolved_at = row.get_u64(0);
                MessageResolution::Merged
            })
        }
        Condition::Work { id: work, revision } => {
            let current = crate::work::read(conn, *work)?;
            if current.revision != *revision {
                return Err(WORK_CHANGED.into());
            }
            conn.execute_cached(
                "INSERT INTO peer_conditions(message,host,work) VALUES(?1,?2,?3)",
                &[id.into(), host.into(), (*work).into()],
            )?;
            (!current.open()).then_some(if current.cancelled {
                MessageResolution::Cancelled
            } else {
                MessageResolution::Finished
            })
        }
        Condition::Reply { recipient } => {
            let original = meta.reply_to_id.as_deref().ok_or("Missing question.")?;
            let rows = conn.query_cached(
                "SELECT c.resolution FROM session_inbox i
                 JOIN session_inbox_meta m ON m.message_id=i.id
                 LEFT JOIN peer_conditions c ON c.message=i.id
                 WHERE i.id=?1 AND i.session=?2 AND i.wrapper_session=?3 AND m.from_session=?4
                 AND m.correlation_id=?5",
                &[
                    original.into(),
                    recipient.as_str().into(),
                    meta.from_session.clone().into(),
                    put.wrapper_session.into(),
                    meta.correlation_id.clone().into(),
                ],
            )?;
            // peer_reply inherited the question's condition on metadata insert.
            return Ok(resolution(rows.first().ok_or(QUESTION_GONE)?.text(0)));
        }
    };
    if let Some(result) = done {
        conn.execute_cached(
            "UPDATE peer_conditions SET resolution=?2,resolved_at=?3 WHERE message=?1",
            &[id.into(), result.as_str().into(), resolved_at.into()],
        )?;
    }
    Ok(done)
}

fn delivery(row: &SqlRow, now: u64) -> MessageDelivery {
    match row.text(0) {
        "queued"
            if MessageDeliveryMode::parse(row.text(9))
                .and_then(|mode| InboxMessage::live_deadline(row.text(8), mode, row.get_u64(10)))
                .is_some_and(|deadline| now >= deadline) =>
        {
            MessageDelivery::Expired
        }
        "queued" => MessageDelivery::Queued,
        "claimed" => MessageDelivery::Claimed,
        "delivered" if row.text(1) == InboxSettle::NOTIFIED && row.get_i64(2) != 0 => {
            if resolution(row.text(4)).is_some() {
                MessageDelivery::Resolved
            } else if row.get_i64(3) != 0 {
                MessageDelivery::Failed
            } else {
                MessageDelivery::Notified
            }
        }
        "delivered" => MessageDelivery::Delivered,
        _ if row.text(1) == InboxSettle::EXPIRED => MessageDelivery::Expired,
        _ if row.text(1) == "resolved" && resolution(row.text(4)).is_some() => {
            MessageDelivery::Resolved
        }
        _ => MessageDelivery::Failed,
    }
}

impl VaporStore {
    /// Return no text or routing information. Only the sender can ask, and
    /// a reply does not reveal a private work number to its author.
    pub fn peer_status(
        &self,
        id: &str,
        sender: Option<&str>,
        now: u64,
    ) -> Result<Option<MessageStatus>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT i.state,i.outcome,b.message IS NOT NULL AND b.opened IS NULL,
                        b.revoked IS NOT NULL,c.resolution,c.url,c.work,m.reply_to_id,i.id,m.delivery_mode,i.created
                 FROM session_inbox_meta m
                 JOIN session_inbox i ON i.id=m.message_id
                 LEFT JOIN peer_conditions c ON c.message=i.id
                 LEFT JOIN peer_batches b ON b.message=i.id
                 WHERE (m.message_id=?1 AND m.from_session IS ?2)
                    OR m.reply_to_id=(SELECT message_id FROM session_inbox_meta
                                      WHERE message_id=?1 AND from_session IS ?2)
                 ORDER BY i.id=?1 DESC,i.rowid DESC LIMIT 2",
                &[id.into(), sender.map_or(SqlVal::Null, SqlVal::from)],
            )?;
            let Some(row) = rows.iter().find(|r| r.text(8) == id) else {
                return Ok(None);
            };
            let until = if row.get_opt_string(7).is_some() {
                None
            } else {
                row.get_opt_string(5)
                    .map(MessageUntil::Merged)
                    .or_else(|| row.get_opt_i64(6).map(|n| MessageUntil::Work(n as u64)))
            };
            Ok(Some(MessageStatus {
                id: id.into(),
                delivery: delivery(row, now),
                until,
                resolution: resolution(row.text(4)),
                reply: rows.iter().find(|r| r.text(8) != id).map(|r| delivery(r, now)),
            }))
        })
    }

    /// Opening a prompt is idempotent. A request can end between the
    /// prompt and the read, including the one whose ID names this batch.
    pub fn peer_read(
        &self,
        id: &str,
        record: &str,
        wrapper: &str,
        now: u64,
    ) -> Result<Option<MessageBatch>, String> {
        self.write_tx(|conn| {
            let rows = conn.query_cached(
                "SELECT i.text,c.resolution,m.expects_reply AND m.correlation_id IS NULL
                 FROM peer_batches b
                 JOIN session_inbox i ON i.id=b.message
                 LEFT JOIN session_inbox_meta m ON m.message_id=i.id
                 LEFT JOIN peer_conditions c ON c.message=i.id
                 WHERE b.batch=?1 AND b.revoked IS NULL AND i.session=?2 AND i.wrapper_session=?3
                 ORDER BY i.created,i.rowid",
                &[id.into(), record.into(), wrapper.into()],
            )?;
            if rows.is_empty() {
                return Ok(None);
            }
            conn.execute_cached(
                "UPDATE peer_batches SET opened=?4
                 WHERE batch=?1 AND opened IS NULL AND revoked IS NULL
                   AND EXISTS (SELECT 1 FROM session_inbox i WHERE i.id=peer_batches.message
                               AND i.session=?2 AND i.wrapper_session=?3)
                   AND NOT EXISTS (SELECT 1 FROM peer_conditions c
                                   WHERE c.message=peer_batches.message AND c.resolution IS NOT NULL)",
                &[id.into(), record.into(), wrapper.into(), now.into()],
            )?;
            let lines = rows
                .iter()
                .filter(|r| r.text(1).is_empty())
                .map(|r| visible_text(r.text(0), r.get_i64(2) != 0))
                .collect();
            Ok(Some(MessageBatch { lines }))
        })
    }
}
