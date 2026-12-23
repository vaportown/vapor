// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Verify a complete published prefix against the bounded local Trail process.
use serde::Serialize;
use serde_json::json;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(PartialEq, Serialize)]
pub(crate) struct SourceRevision {
    pub exchange_id: String,
    pub expected_revision: String,
    #[serde(skip)]
    pub digest_revision: u64,
}

// Exchange IDs can survive rewrites. Bind all displayed prose to one protected
// replay of the native input whose content produced those revisions.
pub(crate) async fn verify(bin: &Path, sid: &str, rows: &[SourceRevision]) -> bool {
    if rows.is_empty() {
        return true;
    }
    if bin.file_name().and_then(|s| s.to_str()) != Some("vapor-trail-0.6.0") {
        // Later protocol versions check the entire prefix using one protected file
        // descriptor. A refusal can never fall back to an older reader.
        let mut cmd = tokio::process::Command::new(bin);
        cmd.arg("summary-verify");
        let Ok(body) = serde_json::to_vec(&json!({"session_id":sid,"revisions":rows})) else {
            return false;
        };
        let Some(reply) = pipe(cmd, Some(&body), 1024).await else {
            return false;
        };
        return serde_json::from_slice::<serde_json::Value>(&reply).is_ok_and(|r| {
            r["action"] == "verified" && r["count"].as_u64() == Some(rows.len() as u64)
        });
    }
    // Separate subprocesses on 0.6.0 cannot prove that several revisions came
    // from one native generation. One turn still has an exact atomic verifier.
    let [row] = rows else {
        return false;
    };
    verify_turn(bin, sid, &row.exchange_id, &row.expected_revision).await
}

/// A single completed turn can follow an undigested gap. Prefix verification
/// starts at turn one, so use the individual exchange and its content revision.
pub(crate) async fn verify_turn(bin: &Path, sid: &str, exchange: &str, revision: &str) -> bool {
    let query = json!({"session_id":sid,"exchange_id":exchange,
        "expected_revision":revision});
    let Ok(body) = serde_json::to_vec(&query) else {
        return false;
    };
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("summary-input");
    let Some(reply) = pipe(cmd, Some(&body), 1024).await else {
        return false;
    };
    serde_json::from_slice::<serde_json::Value>(&reply)
        .is_ok_and(|r| r["action"] == "verified" && r["revision"] == revision)
}

pub(crate) async fn pipe(
    mut cmd: tokio::process::Command,
    input: Option<&[u8]>,
    limit: u64,
) -> Option<Vec<u8>> {
    let work = async {
        let mut child = cmd
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        if let Some(data) = input {
            let mut sink = child.stdin.take()?;
            sink.write_all(data).await.ok()?;
            drop(sink);
        }
        let mut bytes = Vec::new();
        child
            .stdout
            .take()?
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() as u64 > limit || !child.wait().await.ok()?.success() {
            return None;
        }
        Some(bytes)
    };
    tokio::time::timeout(Duration::from_secs(15), work)
        .await
        .ok()?
}
