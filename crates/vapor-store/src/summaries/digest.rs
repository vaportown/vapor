// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What one summary may read and cost, and the identity that keeps its call from running twice.

#[cfg(test)]
use super::VaporStore;
use serde::Deserialize;
use serde_json::{Value, json};
use vapor_proto::ProviderKind;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub session_id: String,
    pub exchange_id: String,
    pub source_revision: String,
    pub vendors: Vec<ProviderKind>,
    retain: String,
    context: String,
    pub max_microfuel: u64,
}

fn hex(s: &str, size: usize) -> bool {
    s.len() == size
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn request(args: &Value) -> Option<Request> {
    let r = Request::deserialize(args).ok()?;
    let (harness, id) = r.session_id.split_once(':')?;
    (ProviderKind::parse_str(harness).is_some()
        && hex(id, 24)
        && r.exchange_id
            .strip_prefix("e_")
            .is_some_and(|id| hex(id, 24))
        && hex(&r.source_revision, 64)
        && r.retain == "local_summaries"
        && r.context == "session_chapter_summaries"
        && (1..=100_000_000).contains(&r.max_microfuel)
        && (1..=3).contains(&r.vendors.len())
        && r.vendors.iter().enumerate().all(|(i, v)| {
            matches!(
                v,
                ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity
            ) && !r.vendors[..i].contains(v)
        }))
    .then_some(r)
}

/// Local charges at or after the subscription meter observation must still fit.
#[derive(Clone, Copy)]
pub struct CapacityQuote {
    pub observed_at: u64,
    pub charged_since: u64,
}

pub(crate) fn charged_since(
    db: &crate::sqlite_ffi::SqliteConn,
    host: &str,
    observed_at: u64,
) -> Result<u64, String> {
    let rows = db.query_cached(
        "SELECT coalesce(sum(b.amount),0) FROM mission_budget_entries b
         JOIN mission_digest_calls d ON d.mission=b.owner AND d.effect=b.effect
         WHERE d.host=?1 AND b.budget_id='turn.summarize' AND b.movement='charge' AND b.at>=?2",
        &[host.into(), observed_at.into()],
    )?;
    Ok(rows[0].get_u64(0))
}

fn request_digest(command: &str, args: &Value) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut canonical = json!([command, args]);
    canonical.sort_all_objects();
    let encoded = serde_json::to_vec(&canonical).map_err(|err| err.to_string())?;
    Ok(format!("sha256:{:x}", Sha256::digest(encoded)))
}

pub(super) fn identity(
    host: &str,
    grant: &Request,
    generation: u64,
    previous: u64,
) -> Result<String, String> {
    request_digest(
        "turn.summarize@1",
        &json!([
            host,
            grant.session_id,
            grant.exchange_id,
            grant.source_revision,
            generation,
            previous
        ]),
    )
}

pub enum Reserved {
    Granted,
    Refused(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Measured<'a> {
    pub microfuel: u64,
    pub basis: &'a str,
}

// [sessions.live] Which sessions to summarize and who may read them are different grants.
#[test]
fn grok_is_a_valid_summary_source_but_not_a_summary_writer() {
    let mut args = json!({"session_id":"grok:2128bc9655e0d9e384b1e180","exchange_id": format!("e_{}","a".repeat(24)),
        "source_revision":"a".repeat(64),"vendors":["claude"],"retain":"local_summaries","context":"session_chapter_summaries","max_microfuel":1});
    assert!(request(&args).is_some());
    args["vendors"] = json!(["grok"]);
    assert!(request(&args).is_none());
    args["session_id"] = json!("codex:2128bc9655e0d9e384b1e180");
    assert!(request(&args).is_none());
}

#[test]
fn opt_in_only_observes_new_local_events_and_revocation_survives_restart() {
    let dir = crate::TestDir::new("vapor-summaries");
    let open = || VaporStore::open(&dir.join("vapor.db"), "fixture").unwrap();
    let db = open();
    let event = |db: &VaporStore, trust: &str, host: &str, record: &str| {
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute_cached(
                "INSERT INTO events(source,type,class,time,received,host,subject,trust,data)
             VALUES('test','session.updated','state',1,1,?1,?2,?3,'{}')",
                &[
                    host.into(),
                    format!("session/{record}").into(),
                    trust.into(),
                ],
            )
            .unwrap();
    };
    event(&db, "internal", "fixture", "old");
    assert!(!db.auto_summary_status("fixture", 100).unwrap().enabled);
    assert!(db.next_summary("fixture", 100).unwrap().is_none());
    assert!(db.set_auto_summary("fixture", "all", 0, 1, 100).is_err());
    db.set_auto_summary("fixture", "claude", 20, 2, 100)
        .unwrap();
    event(&db, "internal", "other", "imported");
    event(&db, "session", "fixture", "external");
    event(&db, "internal", "fixture", "new");
    let job = db.next_summary("fixture", 101).unwrap().unwrap();
    assert_eq!(job.record, "new");
    assert_eq!(job.policy.per_turn_microfuel, 2_000_000);
    assert!(db.next_summary("fixture", 101).unwrap().is_none());
    event(&db, "internal", "fixture", "new");
    db.finish_summary(&job, super::automatic::Progress::Done, 102)
        .unwrap();
    assert!(db.next_summary("fixture", 103).unwrap().is_some());
    db.set_auto_summary("fixture", "off", 0, 0, 104).unwrap();
    drop(db);
    let db = open();
    assert!(db.next_summary("fixture", 999).unwrap().is_none());
    assert!(!db.auto_summary_status("fixture", 999).unwrap().enabled);
}
