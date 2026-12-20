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
use vapor_notify::{How, Kind, Need, State};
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
    if !wire::session_mailbox(request, row.content.refs.session.as_deref())
        || request.expires.is_some_and(|t| t <= now)
    {
        return Ok(None);
    }
    if row.content.need == Some(Need::Permission) || wire::has_permission(request) {
        let source = &row.content;
        let Some(session) = source.refs.session.as_deref() else {
            return Ok(None);
        };
        if source.need != Some(Need::Permission)
            || source.origin.how != How::Declared
            || !matches!(source.origin.signal.as_str(), "agent" | "client")
            || source.refs.browser_tab.is_some()
            || !row.key.starts_with(&format!("session/{session}/ask/"))
            || !wire::one_time(request, Some(session), source.refs.mission.as_deref())
            || actions.len() != 2
        {
            return Ok(None);
        }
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

// Older grants preceded the exact-pair and single-recipient checks. Even
// identical display text now needs a fresh review. Question receipts are unchanged.
fn form_digest(value: &Value, actions: &[String]) -> Result<Vec<u8>, String> {
    if actions.iter().any(|a| wire::decision(a)) {
        digest(&(wire::DECISIONS_FEATURE, value))
    } else {
        digest(value)
    }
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
    Ok((form_digest(&value, &g.actions)? == g.form_digest).then_some(value))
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
            if !checked_epoch(conn)? {
                return Ok(None);
            }
            let grant_id = conn.query_cached("SELECT 'n-'||lower(hex(randomblob(16)))", &[])?[0].get_string(0);
            let mut loc = Locator {
                version: 1, issuer: who.issuer.clone(), audience: who.audience.clone(),
                host_id: who.host_id.clone(), device_id: who.device_id.clone(), grant_id,
                notification_id: notification.into(), seen_updated: seen,
            };
            if !who.matches(&loc) {return Ok(None);}
            let Some(row) = by(conn, "id=?1", notification)? else {return Ok(None)};
            let Some(value) = form(&row, &loc, actions, now, check)? else {return Ok(None)};
            // A repeated prepare can follow a lost response. Reuse only a pending
            // grant for the same account, endpoints, generation and reviewed bytes.
            // An intervening write withdraws the row even at the same timestamp.
            let scope = [
                loc.host_id.as_str().into(), who.issuer.as_str().into(), who.audience.as_str().into(),
                who.account_id.as_str().into(), who.host_device_id.as_str().into(),
                who.device_id.as_str().into(), notification.into(), seen.millis().into(),
                serde_json::to_string(actions).map_err(|_| "invalid actions")?.into(),
                form_digest(&value, actions)?.into(),
            ];
            const SAME: &str = "SELECT id FROM _vapor_paired_answers
                WHERE host=?1 AND issuer=?2 AND audience=?3 AND account=?4 AND host_device=?5
                AND phone=?6 AND notification=?7 AND seen=?8 AND actions=?9 AND form_digest=?10
                AND state='pending' ORDER BY id LIMIT 1";
            if let Some(prior) = conn.query_cached(SAME, &scope)?.first() {
                loc.grant_id = prior.get_string(0);
                return Ok(who.matches(&loc).then_some(Review {locator: loc, form: value}));
            }

            // Leave the reviewed phone in place until the person explicitly
            // withdraws it. A second prepare never silently transfers a decision.
            if actions.iter().any(|a| wire::decision(a)) && !conn.query_cached(
                "SELECT 1 FROM _vapor_paired_answers WHERE notification=?1 AND state IN ('pending','active') LIMIT 1",
                &[notification.into()],
            )?.is_empty() {
                return Ok(None);
            }

            // Only an already withdrawn locator can be forgotten under pressure.
            // In particular, spent entries are how a phone reconciles lost replies.
            const FULL: &str = "SELECT 1 FROM _vapor_paired_answers LIMIT 1 OFFSET 1023";
            const RECLAIM: &str = "DELETE FROM _vapor_paired_answers WHERE id=(
                SELECT id FROM _vapor_paired_answers WHERE host=?1 AND state='withdrawn' LIMIT 1)";
            if !conn.query_cached(FULL, &[])?.is_empty()
                && conn.execute_cached(RECLAIM, &[loc.host_id.as_str().into()])? == 0
            {
                return Ok(None);
            }
            const CREATE: &str = "INSERT INTO _vapor_paired_answers(
                host,issuer,audience,account,host_device,phone,notification,seen,actions,form_digest,id,state)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'pending')";
            let mut values = Vec::from(scope);
            values.push(loc.grant_id.as_str().into());
            conn.execute_cached(CREATE, &values)?;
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

    /// Recover a lost ID for local revocation. Do not read or return forms,
    /// answer hashes, account bindings, or the IDs used to reconcile writes.
    pub fn notification_grants(
        &self,
        request: &wire::GrantQuery,
    ) -> Result<Option<wire::GrantPage>, String> {
        use wire::{GrantPage, GrantSummary};
        let db = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !request.valid() || normalize_device_hex16(&request.host_id) != db.clock.device_hex16() {
            return Ok(None);
        }
        let _snapshot = db.conn.read_snapshot()?;
        if !checked_epoch(&db.conn)? {
            return Ok(None);
        }
        let rows = db.conn.query_cached(
            "SELECT id,phone,notification,state FROM _vapor_paired_answers
             WHERE host=?1 AND id>?2 ORDER BY id LIMIT ?3",
            &[
                request.host_id.as_str().into(),
                request.after.as_deref().unwrap_or("").into(),
                ((GrantPage::LIMIT + 1) as i64).into(),
            ],
        )?;
        let next =
            (rows.len() > GrantPage::LIMIT).then(|| rows[GrantPage::LIMIT - 1].get_string(0));
        let grants = rows
            .iter()
            .take(GrantPage::LIMIT)
            .map(|row| GrantSummary {
                grant_id: row.get_string(0),
                device_id: row.get_string(1),
                notification_id: row.get_string(2),
                state: row.get_string(3),
            })
            .collect();
        let page = GrantPage {
            host_id: request.host_id.clone(),
            grants,
            next,
        };
        Ok(page.matches(request).then_some(page))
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
