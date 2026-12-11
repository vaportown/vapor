// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Device-specific approval for one inspected mailbox notification. Authority is host-local.
pub mod wire;

use super::{NotificationRow, Step, Write, by};
use crate::forum_quotes::TextCheck;
use crate::hlc::normalize_device_hex16;
use crate::session_views::checked_epoch;
use crate::sqlite_ffi::SqliteConn;
use crate::{VaporStore, scrub_text_secrets};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use vapor_events::{Timestamp, Trust};
use vapor_notify::{AnswerPath, Kind, State};
use vapor_proto::session_views::opaque_id;
use wire::{Audience, Disposition, Locator, Submission};

#[derive(serde::Serialize)]
pub struct Review {
    pub locator: Locator,
    pub form: Value,
}

struct Grant {
    actions: Vec<String>,
    form_digest: Vec<u8>,
    state: String,
    request_id: Option<String>,
    input_digest: Option<Vec<u8>>,
}

fn grant(conn: &SqliteConn, who: &Audience, loc: &Locator) -> Result<Option<Grant>, String> {
    let rows = conn.query_cached(
        "SELECT actions,form_digest,state,request_id,input_digest FROM _vapor_paired_answers
         WHERE id=?1 AND host=?2 AND notification=?3 AND seen=?4 AND issuer=?5 AND audience=?6
         AND account=?7 AND host_device=?8 AND phone=?9",
        &[
            loc.grant_id.as_str().into(),
            who.host_id.as_str().into(),
            loc.notification_id.as_str().into(),
            loc.seen_updated.millis().into(),
            who.issuer.as_str().into(),
            who.audience.as_str().into(),
            who.account_id.as_str().into(),
            who.host_device_id.as_str().into(),
            who.device_id.as_str().into(),
        ],
    )?;
    rows.first()
        .map(|r| {
            Ok(Grant {
                actions: r.json(0).map_err(|_| "invalid stored action scope")?,
                form_digest: r.get_blob(1),
                state: r.get_string(2),
                request_id: r.get_opt_string(3),
                input_digest: r.0[4].as_blob().map(<[u8]>::to_vec),
            })
        })
        .transpose()
}

fn visible(value: &Value, check: &TextCheck<'_>) -> Result<bool, String> {
    match value {
        Value::String(text) => Ok(scrub_text_secrets(text).1 == 0 && check(text)?),
        Value::Array(values) => values
            .iter()
            .try_fold(true, |good, v| Ok(good && visible(v, check)?)),
        Value::Object(map) => map
            .values()
            .try_fold(true, |good, v| Ok(good && visible(v, check)?)),
        _ => Ok(true),
    }
}

/// Project only the phone form fields; storage keys, event/browser/quote refs and all resolutions stay local.
fn form(
    row: &NotificationRow,
    loc: &Locator,
    actions: &[String],
    now: Timestamp,
    check: &TextCheck<'_>,
) -> Result<Option<Value>, String> {
    if row.id != loc.notification_id
        || row.life.updated != loc.seen_updated
        || row.life.state == State::Resolved
        || row.life.resolution.is_some()
        || row.content.kind != Kind::NeedsYou
        || row.content.check().is_err()
        || actions.is_empty()
        || actions.len() > 8
    {
        return Ok(None);
    }
    let Some(request) = &row.content.request else {
        return Ok(None);
    };
    if request.answer_path != AnswerPath::Mailbox || request.expires.is_some_and(|t| t <= now) {
        return Ok(None);
    }
    let mut allowed = Vec::with_capacity(actions.len());
    for (i, id) in actions.iter().enumerate() {
        if actions[..i].contains(id) || !wire::offered_answer(id) {
            return Ok(None);
        }
        let Some(a) = request.actions.iter().find(|a| {
            a.id == *id && (a.surfaces.is_empty() || a.surfaces.iter().any(|s| s == "ios"))
        }) else {
            return Ok(None);
        };
        allowed.push(json!({"id":a.id,"label":a.label,"surfaces":["ios"]}));
    }
    let value = json!({"id":row.id, "mission_id":row.content.refs.mission, "session_id":row.content.refs.session,
        "title":row.content.title, "body":row.content.body, "detail":row.content.detail,
        "updated":row.life.updated, "state":row.life.state, "snoozed_until":row.life.snoozed_until,
        "request":{"answer":request.answer,"actions":allowed,"answer_path":"mailbox","expires":request.expires}});
    let wire = serde_json::to_string(&value).map_err(|_| "invalid notification form")?;
    if wire.len() > 96 * 1024 || !check(&wire)? {
        return Ok(None);
    }
    for (field, text) in value.as_object().ok_or("invalid notification form")? {
        // Only this host-owned metadata position can contain a minted task identifier.
        // Registered values are checked even when the generic prefix rule does not apply.
        let safe =
            if field == "session_id" && text.as_str().is_some_and(crate::scrub::is_host_task_id) {
                check(text.as_str().ok_or("invalid session identifier")?)?
            } else {
                visible(text, check)?
            };
        if !safe {
            return Ok(None);
        }
    }
    Ok(Some(value))
}

fn digest(value: &impl serde::Serialize) -> Result<Vec<u8>, String> {
    let data = serde_json::to_vec(value).map_err(|_| "invalid notification bytes")?;
    Ok(Sha256::digest(data).to_vec())
}

fn reviewed(
    conn: &SqliteConn,
    loc: &Locator,
    g: &Grant,
    now: Timestamp,
    check: &TextCheck<'_>,
) -> Result<Option<Value>, String> {
    let Some(row) = by(conn, "id=?1", &loc.notification_id)? else {
        return Ok(None);
    };
    let Some(value) = form(&row, loc, &g.actions, now, check)? else {
        return Ok(None);
    };
    Ok((digest(&value)? == g.form_digest).then_some(value))
}

/// Recheck the same host and deadline on the locked source immediately before a write.
fn live_write_time(
    conn: &SqliteConn,
    loc: &Locator,
    current_link: &dyn Fn() -> Option<Timestamp>,
) -> Result<Option<Timestamp>, String> {
    let Some(row) = by(conn, "id=?1", &loc.notification_id)? else {
        return Ok(None);
    };
    let Some(request) = row.content.request else {
        return Ok(None);
    };
    Ok(current_link().filter(|now| request.expires.is_none_or(|expiry| expiry > *now)))
}

impl VaporStore {
    /// The caller is a verified local person selecting an independently verified recipient.
    /// This produces only a pending review. It cannot serve the phone until the person approves it.
    pub fn prepare_notification_pair(
        &self,
        who: &Audience,
        notification: &str,
        seen: Timestamp,
        actions: &[String],
        now: Timestamp,
        check: &TextCheck<'_>,
    ) -> Result<Option<Review>, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&who.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        db.conn.with_tx(|conn| {
            const FULL: &str = "SELECT 1 FROM _vapor_paired_answers LIMIT 1 OFFSET 1023";
            if !checked_epoch(conn)? || !conn.query_cached(FULL, &[])?.is_empty() {
                return Ok(None);
            }
            let grant_id = conn.query_cached("SELECT 'n-'||lower(hex(randomblob(16)))", &[])?[0].get_string(0);
            let loc = Locator {
                version: 1, issuer: who.issuer.clone(), audience: who.audience.clone(),
                host_id: who.host_id.clone(), device_id: who.device_id.clone(), grant_id,
                notification_id: notification.into(), seen_updated: seen,
            };
            if !who.matches(&loc) {return Ok(None);}
            let Some(row) = by(conn, "id=?1", notification)? else {return Ok(None)};
            let Some(value) = form(&row, &loc, actions, now, check)? else {return Ok(None)};
            const CREATE: &str = "INSERT INTO _vapor_paired_answers(
                id,host,issuer,audience,account,host_device,phone,notification,seen,actions,form_digest,state)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'pending')";
            let action_json = serde_json::to_string(actions).map_err(|_| "invalid actions")?;
            conn.execute_cached(CREATE, &[
                loc.grant_id.as_str().into(), loc.host_id.as_str().into(), who.issuer.as_str().into(),
                who.audience.as_str().into(), who.account_id.as_str().into(), who.host_device_id.as_str().into(),
                who.device_id.as_str().into(), notification.into(), seen.millis().into(),
                action_json.into(), digest(&value)?.into(),
            ])?;
            Ok(Some(Review {locator: loc, form: value}))
        })
    }

    pub fn approve_notification_pair(
        &self,
        who: &Audience,
        loc: &Locator,
        now: Timestamp,
        check: &TextCheck<'_>,
        current_link: &dyn Fn() -> Option<Timestamp>,
    ) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !who.matches(loc) || normalize_device_hex16(&who.host_id) != db.clock.device_hex16() {
            return Ok(false);
        }
        db.conn.with_tx(|conn| {
            if !checked_epoch(conn)? {
                return Ok(false);
            }
            let Some(g) = grant(conn, who, loc)? else {
                return Ok(false);
            };
            if g.state != "pending" || reviewed(conn, loc, &g, now, check)?.is_none() {
                return Ok(false);
            }
            // The person's request may have waited for the writer or for projection.
            // Check the same signed-in host immediately before activating the grant.
            if live_write_time(conn, loc, current_link)?.is_none() {
                return Ok(false);
            }
            conn.execute_cached(
                "UPDATE _vapor_paired_answers SET state='active' WHERE id=?1",
                &[loc.grant_id.as_str().into()],
            )?;
            Ok(true)
        })
    }

    /// Local-person revocation succeeds even if the paired phone is offline or was unpaired.
    pub fn revoke_notification_pair(&self, host: &str, id: &str) -> Result<bool, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !opaque_id(id, "n-") || normalize_device_hex16(host) != db.clock.device_hex16() {
            return Ok(false);
        }
        db.conn.with_tx(|conn| {
            if !checked_epoch(conn)? {
                return Ok(false);
            }
            Ok(!conn
                .query_cached(
                    "DELETE FROM _vapor_paired_answers WHERE id=?1 AND host=?2 RETURNING 1",
                    &[id.into(), host.into()],
                )?
                .is_empty())
        })
    }

    pub fn show_paired_notification(
        &self,
        who: &Audience,
        loc: &Locator,
        now: Timestamp,
        check: &TextCheck<'_>,
    ) -> Result<Option<Value>, String> {
        self.notification_form_in_state(who, loc, now, check, "active")
    }

    /// Only the person preparing the grant may receive its unapproved projection.
    pub fn pending_notification_form(
        &self,
        who: &Audience,
        loc: &Locator,
        now: Timestamp,
        check: &TextCheck<'_>,
    ) -> Result<Option<Value>, String> {
        self.notification_form_in_state(who, loc, now, check, "pending")
    }

    fn notification_form_in_state(
        &self,
        who: &Audience,
        loc: &Locator,
        now: Timestamp,
        check: &TextCheck<'_>,
        state: &str,
    ) -> Result<Option<Value>, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !who.matches(loc) || normalize_device_hex16(&who.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(None);
        }
        let Some(g) = grant(&db.conn, who, loc)? else {
            return Ok(None);
        };
        if g.state != state {
            return Ok(None);
        }
        reviewed(&db.conn, loc, &g, now, check)
    }
}

/// Only the host sees a newly applied transition; use its ordinary mailbox wake after commit.
/// A replay has no edge to deliver. The remote response contains only the receipt.
pub struct Answered {
    pub disposition: Disposition,
    pub(crate) newly_applied: Option<Value>,
}
impl Answered {
    pub fn into_newly_applied(self) -> Option<Value> {
        self.newly_applied
    }
}

fn status(
    conn: &SqliteConn,
    loc: &Locator,
    g: &Grant,
    id: &str,
    now: Timestamp,
    check: &TextCheck<'_>,
) -> Result<Disposition, String> {
    Ok(match g.state.as_str() {
        "spent" if g.request_id.as_deref() == Some(id) => Disposition::Applied,
        "spent" | "elsewhere" => Disposition::AlreadyResolvedElsewhere,
        "active" if reviewed(conn, loc, g, now, check)?.is_some() => Disposition::NotApplied,
        _ => Disposition::Unavailable,
    })
}

impl VaporStore {
    pub fn notification_pair_receipt(
        &self,
        who: &Audience,
        loc: &Locator,
        id: &str,
        now: Timestamp,
        check: &TextCheck<'_>,
    ) -> Result<Disposition, String> {
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !who.matches(loc)
            || !opaque_id(id, "")
            || normalize_device_hex16(&who.host_id) != db.clock.device_hex16()
        {
            return Ok(Disposition::Unavailable);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(Disposition::Unavailable);
        }
        let Some(g) = grant(&db.conn, who, loc)? else {
            return Ok(Disposition::Unavailable);
        };
        status(&db.conn, loc, &g, id, now, check)
    }

    pub fn answer_notification_pair(
        &self,
        who: &Audience,
        loc: &Locator,
        sub: &Submission,
        now: Timestamp,
        check: &TextCheck<'_>,
        current_link: &dyn Fn() -> Option<Timestamp>,
    ) -> Result<Answered, String> {
        let plain = |disposition| Answered {
            disposition,
            newly_applied: None,
        };
        if !who.matches(loc) || !sub.matches(loc) {
            return Ok(plain(Disposition::Unavailable));
        }
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if normalize_device_hex16(&who.host_id) != db.clock.device_hex16() {
            return Ok(plain(Disposition::Unavailable));
        }
        db.conn.with_tx(|conn| {
            if !checked_epoch(conn)? { return Ok(plain(Disposition::Unavailable)); }
            let Some(g) = grant(conn, who, loc)? else { return Ok(plain(Disposition::Unavailable)); };
            let disposition = status(conn, loc, &g, &sub.request_id, now, check)?;
            let input_digest = digest(sub)?;
            if disposition == Disposition::Applied && g.input_digest.as_deref() != Some(input_digest.as_slice()) {
                return Ok(plain(Disposition::Unavailable));
            }
            if disposition != Disposition::NotApplied {return Ok(plain(disposition));}
            if !g.actions.contains(&sub.action) {return Ok(plain(Disposition::Unavailable));}
            // The request may have waited for SQLite or for the current text policy.
            // Use a current pairing and host clock at the actual commitment.
            let Some(now) = live_write_time(conn, loc, current_link)? else {
                return Ok(plain(Disposition::Unavailable));
            };
            let writer = format!("paired-device/{}", who.device_id);
            let w = Write { host: &who.host_id, writer: &writer, request_id: None, trust: Trust::External, now };
            let step = Step::Answer { given: sub.given(), seen: Some(loc.seen_updated) };
            let receipt = VaporStore::notification_step_in(conn, w, &loc.notification_id, &step, Some("ios"))?;
            let Ok(Some(applied)) = receipt else { return Ok(plain(Disposition::Unavailable)) };
            if !applied.applied {return Ok(plain(Disposition::OutcomeUnknown));}
            const CONSUME: &str = "UPDATE _vapor_paired_answers SET state='spent',request_id=?2,input_digest=?3 WHERE id=?1";
            conn.execute_cached(CONSUME, &[loc.grant_id.as_str().into(), sub.request_id.as_str().into(), input_digest.into()])?;
            Ok(Answered { disposition: Disposition::Applied, newly_applied: Some(applied.response) })
        })
    }
}

#[cfg(test)]
mod tests;
