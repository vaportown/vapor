// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A Mission owns the effect key. The browser owns the observation under that key.
use super::{MissionEffect, VaporStore, admission::request_digest, executor::settle};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    session: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Columns {
    id: String,
    filter: String,
    amount: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    function: String,
    origin: String,
    profile: String,
    pages: Vec<Page>,
    columns: Columns,
    equals: String,
}

fn ascii_name(s: &str, max: usize, extra: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

// Parse the authority separately so paths, credentials, and default-port aliases never enter a receipt.
fn valid_origin(raw: &str) -> bool {
    let Some((scheme, authority)) = raw.split_once("://") else {
        return false;
    };
    if raw.len() > 255 || !matches!(scheme, "http" | "https") {
        return false;
    }
    let Ok(parsed) = authority.parse::<http::uri::Authority>() else {
        return false;
    };
    let host = parsed.host();
    let host_ok = if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        ip.parse::<std::net::Ipv6Addr>()
            .is_ok_and(|v| v.to_string() == ip)
    } else {
        host.split('.')
            .all(|s| ascii_name(s, 63, b"-") && !s.starts_with('-') && !s.ends_with('-'))
            && !host.bytes().any(|b| b.is_ascii_uppercase())
    };
    host_ok
        && match parsed.port_u16() {
            Some(port) => {
                port > 0
                    && port != if scheme == "https" { 443 } else { 80 }
                    && format!("{host}:{port}") == authority
            }
            None => host == authority,
        }
}

pub(super) fn valid_request(value: &Value) -> bool {
    let Ok(r) = serde_json::from_value::<Request>(value.clone()) else {
        return false;
    };
    let p = &r.profile;
    let labels = [&r.columns.id, &r.columns.filter, &r.columns.amount];
    let mut tabs = HashSet::new();
    let mut paths = HashSet::new();
    r.function == "table.sum@1"
        && ascii_name(p, 128, b"-_:.@")
        && !p.starts_with('.')
        && !p.contains("..")
        && !p
            .split(':')
            .next()
            .is_some_and(|v| v.eq_ignore_ascii_case("ephemeral"))
        && valid_origin(&r.origin)
        && (1..=8).contains(&r.pages.len())
        && r.pages.iter().all(|page| {
            page.session.len() == 36
                && page.session.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
                && tabs.insert(page.session.to_ascii_lowercase())
                && ascii_name(&page.path, 256, b"-./_~")
                && page.path.starts_with('/')
                && !page.path.contains("//")
                && !page.path.split('/').any(|s| matches!(s, "." | ".."))
                && paths.insert(&page.path)
        })
        && labels.iter().collect::<HashSet<_>>().len() == 3
        && labels.into_iter().chain([&r.equals]).all(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.trim() == s
                && s.bytes().all(|b| (32..=126).contains(&b))
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    amount: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    function: String,
    pages: usize,
    rows: usize,
    matches: Vec<Row>,
    total: u64,
}

fn verified(args: &Value, result: &Value) -> bool {
    let Ok(e) = serde_json::from_value::<Evidence>(result.clone()) else {
        return false;
    };
    e.function == "table.sum@1"
        && args["pages"].as_array().is_some_and(|p| e.pages == p.len())
        && e.rows <= e.pages * 500
        && e.matches.len() <= e.rows.min(100)
        && e.matches
            .iter()
            .all(|r| ascii_name(&r.id, 64, b"-._") && r.amount <= 1_000_000_000)
        && e.matches.windows(2).all(|pair| pair[0].id < pair[1].id)
        && e.matches.iter().map(|r| r.amount).sum::<u64>() == e.total
}

pub struct BrowserDispatch {
    pub key: String,
    pub request: Value,
    pub recover: bool,
    mission: String,
    effect: String,
}

impl VaporStore {
    /// Claim exactly once before RPC. Started and unknown rows may only observe or fence.
    // spec[impl journal.intent-first]
    pub fn claim_browser_read(
        &self,
        effect: &MissionEffect,
        at: u64,
    ) -> Result<Option<BrowserDispatch>, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(None);
        };
        inner.conn.with_tx(|db| {
            let rows = db.query_cached(
                "SELECT e.args,e.state,e.claim,a.claim,a.claim_state,a.status FROM mission_effects e
                 JOIN mission_actors a ON a.id=e.mission WHERE e.mission=?1 AND e.key=?2 AND a.origin_host=?3
                 AND e.command='browser.read@1' AND e.state IN ('planned','started','unknown') AND e.next_attempt<=?4",
                &[effect.mission.as_str().into(), effect.key.as_str().into(), host.into(), at.into()])?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let args: Value = row.json(0).map_err(|_| "invalid read arguments")?;
            let recover = row.get_string(1) != "planned";
            if !recover {
                let reason = if row.get_u64(2) != row.get_u64(3) || row.get_string(4) != "held" {
                    Some("claim_lost")
                } else if !valid_request(&args) {
                    Some("invalid")
                // spec[impl journal.unknown-pending]
                } else if super::executor::unknown_blocks(db, &effect.mission, &effect.key)? {
                    Some("unknown_pending")
                } else {
                    match row.get_string(5).as_str() {
                        "active" => None,
                        "paused" => Some("paused"),
                        _ => Some("ending"),
                    }
                };
                if let Some(reason) = reason {
                    settle(db, &effect.mission, &effect.key, "failed", Some(reason), None, at)?;
                    return Ok(None);
                }
            }
            let key = request_digest("browser.read@1", &json!([host, effect.mission, effect.key, args]))?;
            db.execute_cached(
                "UPDATE mission_effects SET state=CASE state WHEN 'planned' THEN 'started' ELSE state END,
                 started_at=coalesce(started_at,?3), next_attempt=?4 WHERE mission=?1 AND key=?2",
                &[effect.mission.as_str().into(), effect.key.as_str().into(), at.into(), at.saturating_add(15).into()])?;
            Ok(Some(BrowserDispatch {
                key: key.trim_start_matches("sha256:").to_owned(),
                request: args,
                recover,
                mission: effect.mission.clone(),
                effect: effect.key.clone(),
            }))
        })
    }

    /// A lost or malformed reply can only lead to observation. Recovery can
    /// publish a failure only after the browser fenced the original key.
    // spec[impl journal.failed-fenced]
    pub fn finish_browser_read(
        &self,
        call: &BrowserDispatch,
        receipt: Option<&Value>,
        at: u64,
    ) -> Result<bool, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = inner.effects_host() else {
            return Ok(false);
        };
        inner.conn.with_tx(|db| {
            if db.query_cached(
                "SELECT 1 FROM mission_effects e JOIN mission_actors a ON a.id=e.mission WHERE e.mission=?1 AND e.key=?2
                 AND a.origin_host=?3 AND e.command='browser.read@1' AND e.state IN ('started','unknown')",
                &[call.mission.as_str().into(),call.effect.as_str().into(),host.into()])?.is_empty() { return Ok(false) }
            let receipt = receipt.filter(|r| r["key"].as_str() == Some(call.key.as_str()));
            let (state, reason, evidence) = match receipt.and_then(|r| Some((r["state"].as_str()?, r))) {
                Some(("ok", r)) if r["reason"].is_null() && verified(&call.request, &r["result"]) =>
                    ("ok", None, Some(&r["result"])),
                Some(("failed", r)) if r["result"].is_null() && matches!(r["reason"].as_str(), Some("scope" | "contract" | "interrupted" | "browser_unavailable" | "not_built" | "grant")) =>
                    ("failed", r["reason"].as_str(), None),
                _ => {
                    db.execute_cached("UPDATE mission_effects SET next_attempt=?3 WHERE mission=?1 AND key=?2",
                        &[call.mission.as_str().into(), call.effect.as_str().into(), at.saturating_add(if call.recover { 300 } else { 1 }).into()])?;
                    ("unknown", Some("browser_unavailable"), None)
                }
            };
            settle(db, &call.mission, &call.effect, state, reason, evidence, at)
        })
    }
}
