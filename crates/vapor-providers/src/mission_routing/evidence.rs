// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The requested model and the model reported in the session's own turn.
use super::{ModelFamily, ModelRoute};
use crate::{interrupted, mission_receipts, trail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, io, path::Path};
use vapor_proto::{LeaseToken, ProviderKind};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RouteEvidence {
    pub lease: LeaseToken,
    pub provider: ProviderKind,
    pub family: ModelFamily,
    pub requested_model: String,
    pub requested_effort: String,
    pub observed_model: Option<String>,
    pub observation: Option<String>,
}

pub fn record_route(
    home: &Path,
    run: &str,
    lease: LeaseToken,
    route: &ModelRoute,
) -> io::Result<()> {
    let dir = mission_receipts::run_dir(home, run)?;
    let record = RouteEvidence {
        lease,
        provider: route.provider,
        family: route.family,
        requested_model: route.model.clone(),
        requested_effort: route.effort.clone(),
        observed_model: None,
        observation: None,
    };
    mission_receipts::publish(
        &dir.join(format!("route-{}", lease.0)),
        &serde_json::to_vec(&record)?,
    )
}

fn reported(harness: &str, id: &str, tail: &str) -> Option<(String, &'static str)> {
    for line in tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let observed = match harness {
            "claude"
                if v["type"] == "assistant"
                    && v["sessionId"] == id
                    && v["isSidechain"] != true
                    && v["agentId"].is_null()
                    && v["isApiErrorMessage"] != true =>
            {
                v["message"]["model"]
                    .as_str()
                    .map(|id| (id, "assistant_response"))
            }
            "antigravity" if v["source"] == "MODEL" && v["type"] == "PLANNER_RESPONSE" => {
                v["model"].as_str().map(|id| (id, "planner_response"))
            }
            "codex" if v["type"] == "turn_context" => v["payload"]["model"]
                .as_str()
                .map(|id| (id, "turn_context")),
            _ => None,
        };
        if let Some((model, from)) = observed
            && trail::model_id(model)
        {
            return Some((model.into(), from));
        }
    }
    None
}

/// Store the first model reported by the exact transcript that Trail linked to this lease.
/// Absence of output keeps the route pending.
pub fn observe_route(
    home: &Path,
    run: &str,
    lease: LeaseToken,
    source: &mission_receipts::Source,
) -> io::Result<()> {
    let dir = mission_receipts::run_dir(home, run)?;
    let path = dir.join(format!("observed-{}", lease.0));
    if path.is_file() {
        return Ok(());
    }
    let tail = interrupted::read_tail(&source.path, 256 * 1024)?;
    if let Some(model) = reported(&source.harness, &source.id, &tail) {
        match mission_receipts::publish(&path, &serde_json::to_vec(&model)?) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
    }
    Ok(())
}

pub fn run_routes(home: &Path, run: &str) -> Result<Vec<RouteEvidence>, String> {
    fn rows(home: &Path, run: &str) -> io::Result<Vec<RouteEvidence>> {
        let dir = mission_receipts::run_dir(home, run)?;
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e),
        };
        let mut out = vec![];
        for (index, entry) in entries.take(1025).enumerate() {
            if index == 1024 {
                return Err(io::Error::other(
                    "Mission pass directory exceeds 1024 records",
                ));
            }
            let entry = entry?;
            let name = entry.file_name();
            let Some(token) = name
                .to_str()
                .and_then(|n| n.strip_prefix("route-"))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            if out.len() >= 128 {
                return Err(io::Error::other(
                    "Mission route history exceeds 128 segments",
                ));
            }
            let read = |p: &Path| {
                use io::Read;
                let mut buf = Vec::new();
                if !p.symlink_metadata()?.is_file() {
                    return Err(io::Error::other("Expected route record"));
                }
                fs::File::open(p)?.take(2049).read_to_end(&mut buf)?;
                if buf.len() > 2048 {
                    return Err(io::Error::other("Mission route record exceeds 2 KiB"));
                }
                Ok(buf)
            };
            let mut row: RouteEvidence = serde_json::from_slice(&read(&entry.path())?)?;
            if row.lease.0 != token {
                return Err(io::Error::other("Mission route lease changed"));
            }
            match read(&dir.join(format!("observed-{token}"))) {
                Ok(bytes) => {
                    let (id, source) = serde_json::from_slice::<(String, String)>(&bytes)?;
                    row.observed_model = Some(id);
                    row.observation = Some(source);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            out.push(row);
        }
        out.sort_by_key(|r| r.lease);
        Ok(out)
    }
    rows(home, run).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observations_require_provider_turn_fields() {
        let tail = r#"{"type":"user","message":{"model":"fake"}}
{"type":"assistant","sessionId":"a","message":{"model":"claude-opus-12"}}
{"type":"assistant","sessionId":"b","message":{"model":"claude-opus-13"}}
{"type":"assistant","sessionId":"a","agentId":"child","message":{"model":"claude-opus-14"}}"#;
        assert_eq!(
            reported("claude", "a", tail),
            Some(("claude-opus-12".into(), "assistant_response"))
        );
        assert_eq!(reported("codex", "a", tail), None);
    }
}
