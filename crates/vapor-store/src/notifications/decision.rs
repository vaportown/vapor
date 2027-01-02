// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] Keep evidence private to the exact question it illustrates.
//! Its normal record carries only the words, available actions and a short revision.

use super::*;
use vapor_proto::home::{DECISION_IMAGE_BYTES, DECISION_INFO_CHARS, Decision};

/// Static PNGs decoded and re-encoded by the daemon. Never printed in a receipt.
pub struct DecisionImages {
    pub before: Vec<u8>,
    pub after: Vec<u8>,
}

const TOTAL_BYTES: u64 = 64 * 1024 * 1024;

impl NotificationRow {
    pub fn decision(&self) -> Option<Decision> {
        if self.content.need != Need::Question || self.content.origin.how != How::Declared {
            return None;
        }
        let comparison = match self.content.origin.signal.as_str() {
            "comparison" => true,
            "decision" => false,
            _ => return None,
        };
        Some(Decision {
            comparison,
            original: None,
            requested: self.content.request.as_ref()?.answer_path == vapor_notify::AnswerPath::None,
        })
    }
}

pub(super) fn reserved(conn: &SqliteConn, key: &str) -> Result<bool, String> {
    Ok(!conn
        .query_cached(
            "SELECT 1 FROM notifications WHERE key=?1 AND state<>'resolved'
          AND signal IN ('decision','comparison')",
            &[key.into()],
        )?
        .is_empty())
}

/// A second command gets a new request id. It can arrive after another
/// terminal has submitted revised evidence. Never revive its older question.
fn matching(
    conn: &SqliteConn,
    key: &str,
    revision: &[u8; 32],
) -> Result<Option<NotificationRow>, String> {
    conn.query_cached(
        &format!(
            "SELECT {COLUMNS} FROM notifications n WHERE n.key=?1 AND EXISTS
            (SELECT 1 FROM _vapor_notification_decisions d
             WHERE d.notification=n.id AND d.revision=?2)
             ORDER BY n.rowid DESC LIMIT 1"
        ),
        &[key.into(), revision.to_vec().into()],
    )?
    .first()
    .map(decode)
    .transpose()
}

pub(super) fn person(w: &Write<'_>) -> bool {
    w.trust == Trust::Internal && w.writer == "user"
}

/// [queue.answer-once] A claimed line may already be on its way to a
/// wrapper. Never offer it a second time after a lost acknowledgement.
pub(super) fn retire_request(conn: &SqliteConn, id: &str) -> Result<(), String> {
    forget_delivery(conn, id, "request_info")?;
    conn.execute(
        "DELETE FROM session_inbox WHERE id='ask/info/'||?1 AND source='ask'
         AND state IN ('queued','claimed')",
        &[id.into()],
    )?;
    Ok(())
}

impl VaporStore {
    /// Changing the evidence replaces the entire question, even when the options
    /// are identical. A lost response must not change the version, count or order.
    pub fn open_decision(
        &self,
        w: Write<'_>,
        new_id: &str,
        key: &str,
        mut content: Content,
        revision: [u8; 32],
        images: Option<DecisionImages>,
    ) -> Result<Result<Value, Refusal>, String> {
        content.origin.signal = if images.is_some() {
            "comparison"
        } else {
            "decision"
        }
        .into();
        if let Err(why) = vapor_notify::record::check_key(key).and_then(|()| content.check()) {
            return Ok(Err(Refusal::Invalid(why)));
        }
        if content.need != Need::Question
            || content.origin.how != How::Declared
            || !content.request.as_ref().is_some_and(|r| {
                r.answer_path == vapor_notify::AnswerPath::Mailbox
                    && r.answer
                        .as_ref()
                        .is_some_and(|a| a.kind == vapor_notify::AnswerKind::Choice)
            })
        {
            return Ok(Err(Refusal::Invalid("A decision needs a choice.".into())));
        }
        let guard = self.lock();
        let res = tx_or_refuse(&guard.conn, |conn| {
            let same = matching(conn, key, &revision)?;
            if let Some(repeat) = repeated(conn, &w, "decision", None)? {
                let saved = match repeat {
                    Ok(value) => value,
                    Err(err) => return Ok(Err(err)),
                };
                if !same.is_some_and(|row| saved["notification"]["id"] == row.id) {
                    return Ok(Err(Refusal::Invalid(
                        "This request id names another decision.".into(),
                    )));
                }
                return Ok(Ok(saved));
            }
            let active = unresolved(conn, key)?;
            if active.as_ref().is_some_and(|row| row.decision().is_none()) {
                return Ok(Err(Refusal::Invalid(
                    "Choose another key. A notification uses this one.".into(),
                )));
            }
            if let Some(old) = same {
                // A superseded revision carries no answer. Don't return an answer
                // from an earlier decision while another one is pending.
                if active.as_ref().is_some_and(|a| a.id != old.id)
                    && old
                        .life
                        .resolution
                        .as_ref()
                        .is_none_or(|r| r.reason != Reason::Superseded)
                {
                    return Ok(Err(Refusal::Stale));
                }
                let reply = json!({"notification":old.view(), "opened":false});
                remember(conn, &w, "decision", &old.id, &reply)?;
                return Ok(Ok(reply));
            }
            let mut w = w;
            if let Some(old) = active {
                let after = Timestamp::from_millis(old.life.updated.millis().saturating_add(1));
                step_in(conn, &w, old, &Step::Resolve(Reason::Superseded))?
                    .map_err(|_| "An open decision refused replacement.")?;
                w.now = w.now.max(after);
            }
            let (before, after) = if let Some(images) = images {
                let (before, after) = (images.before, images.after);
                let size = 1..=DECISION_IMAGE_BYTES;
                if !size.contains(&before.len()) || !size.contains(&after.len()) {
                    return Ok(Err(Refusal::Invalid(
                        "Each PNG can take up to 2 MiB.".into(),
                    )));
                }
                let used = conn.query_cached(
                    "SELECT coalesce(sum(length(before_png)+length(after_png)),0)
                     FROM _vapor_notification_decisions WHERE before_png IS NOT NULL",
                    &[],
                )?[0]
                    .get_u64(0);
                if used.saturating_add((before.len() + after.len()) as u64) > TOTAL_BYTES {
                    return Ok(Err(Refusal::Invalid(
                        "Open comparisons can take up to 64 MiB. Close one before adding more."
                            .into(),
                    )));
                }
                (before.into(), after.into())
            } else {
                (SqlVal::Null, SqlVal::Null)
            };
            let (row, _) = open_in(conn, &w, new_id, key, content)?;
            conn.execute_cached(
                "INSERT INTO _vapor_notification_decisions(notification,revision,before_png,after_png)
                 VALUES (?1,?2,?3,?4)",
                &[row.id.as_str().into(), revision.to_vec().into(), before, after],
            )?;
            let reply = json!({"notification":row.view(),"opened":true});
            remember(conn, &w, "decision", &row.id, &reply)?;
            Ok(Ok(reply))
        })?;
        self.record_commit();
        Ok(res)
    }

    /// Read both images and check the version in a single SQLite snapshot.
    pub fn decision_images(
        &self,
        id: &str,
        seen: Timestamp,
    ) -> Result<Option<DecisionImages>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT d.before_png,d.after_png FROM _vapor_notification_decisions d
                 JOIN notifications n ON n.id=d.notification
                 WHERE n.id=?1 AND n.updated=?2 AND n.state<>'resolved' AND n.signal='comparison'",
                &[id.into(), int(seen.millis())],
            )?;
            Ok(rows.first().and_then(|row| {
                Some(DecisionImages {
                    before: row.0[0].as_blob()?.to_vec(),
                    after: row.0[1].as_blob()?.to_vec(),
                })
            }))
        })
    }

    /// Read after checking the same access as the answer to this question.
    pub fn decision_request(&self, id: &str) -> Result<Option<(Timestamp, String)>, String> {
        self.read(|conn| {
            let rows = conn.query_cached(
                "SELECT requested_from,requested FROM _vapor_notification_decisions
                 WHERE notification=?1 AND requested IS NOT NULL",
                &[id.into()],
            )?;
            Ok(rows
                .first()
                .map(|r| (Timestamp::from_millis(r.get_u64(0)), r.get_string(1))))
        })
    }

    /// Only the ID and the session belong in a wake. The person's words
    /// stay in the private decision until the original session reads them.
    pub fn pending_decision_requests(&self, through: u64) -> Result<Vec<(String, String)>, String> {
        self.read(|conn| {
            Ok(conn
                .query_cached(
                    "SELECT n.id,n.session FROM notification_deliveries d
                 JOIN notifications n ON n.id=d.notification
                 WHERE d.surface='session_inbox' AND d.firing='request_info' AND d.at<=?1
                 AND n.state<>'resolved' AND n.session IS NOT NULL ORDER BY d.at,n.id",
                    &[int(through)],
                )?
                .iter()
                .map(|row| (row.get_string(0), row.get_string(1)))
                .collect())
        })
    }

    /// Receipt of a question retires only the wake, never the decision.
    pub fn finish_decision_request(&self, id: &str) -> Result<(), String> {
        self.write_tx(|conn| retire_request(conn, id))
    }

    /// A request leaves the question open but withdraws its answer path until
    /// a new revision replaces it. Its reminder is separate from any answer.
    pub fn request_decision_info(
        &self,
        w: Write<'_>,
        id: &str,
        seen: Timestamp,
        question: &str,
    ) -> Result<Result<bool, Refusal>, String> {
        if !person(&w) {
            return Ok(Err(Refusal::Invalid(
                "Only the person can request more evidence.".into(),
            )));
        }
        let question = question.trim();
        if question.is_empty()
            || question.chars().count() > DECISION_INFO_CHARS
            || question
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return Ok(Err(Refusal::Invalid(
                "Write a question of up to 4,000 characters.".into(),
            )));
        }
        let guard = self.lock();
        let res = tx_or_refuse(&guard.conn, |conn| {
            let Some(mut row) = by(conn, "id=?1 AND state<>'resolved'", id)? else {
                return Ok(Err(Refusal::Stale));
            };
            let Some(decision) = row.decision() else {
                return Ok(Err(Refusal::Stale));
            };
            if decision.requested {
                let retry = conn.query_cached(
                    "SELECT 1 FROM _vapor_notification_decisions
                     WHERE notification=?1 AND requested_from=?2 AND requested=?3",
                    &[id.into(), int(seen.millis()), question.into()],
                )?;
                return Ok(if retry.is_empty() {
                    Err(Refusal::Stale)
                } else {
                    Ok(false)
                });
            }
            if row.life.updated != seen
                || conn.execute_cached(
                    "UPDATE _vapor_notification_decisions SET requested=?1, requested_from=?2
                 WHERE notification=?3 AND requested IS NULL",
                    &[question.into(), int(seen.millis()), id.into()],
                )? != 1
            {
                return Ok(Err(Refusal::Stale));
            }
            // Preserve the choices for someone reopening the decision, with
            // no controls that could submit them on an older client.
            if let Some(answer) = row.content.request.as_ref().and_then(|r| r.answer.as_ref()) {
                let detail = row.content.detail.get_or_insert_default();
                if !detail.is_empty() {
                    detail.push('\n');
                }
                detail.push_str("Choices · ");
                detail.push_str(&answer.options.join(" · "));
            }
            row.content.request = Some(vapor_notify::Request::open_only());
            if let Err(why) = row.content.check() {
                return Ok(Err(Refusal::Invalid(why)));
            }
            let (life, effect) = machine::step(
                &row.life,
                &row.content,
                &Command::Report { changed: true },
                w.now,
            )
            .map_err(|_| "The decision refused a change.")?;
            row.life = life;
            write(conn, &row, false, w.now)?;
            record(conn, &row, effect.events(), &w)?;
            if let Some(session) = row.content.refs.session.as_deref()
                && row.key.starts_with(&format!("session/{session}/ask/"))
            {
                pending_delivery(conn, id, "request_info", w.now)?;
            }
            Ok(Ok(true))
        })?;
        self.record_commit();
        Ok(res)
    }
}
