// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The relay commits a request atomically. Split a rejected request only
//! between independent mutations, and acknowledge only the exact sent rows.
use super::{ReplicaTransport, SyncPushRequest, SyncPushResponse, VaporStore, uploads::Permit};
use crate::sync_blobs;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use vapor_proto::SyncOp;

pub(super) const MAX_PUSH: usize = 1024 * 1024;
const PAGE: usize = 40;
// A decision, immutable answer revision and question projection are adjacent.
const LOOKAHEAD: usize = 2;
const MAX_ATTEMPTS: usize = 16;

pub(super) fn icon_digest<'a>(
    namespace: &str,
    table: &str,
    pk: &str,
    value: &'a Value,
) -> Option<&'a str> {
    let icon = if namespace == "core" && table == "core_record_facets" {
        let [kind, _, name] = serde_json::from_str::<[String; 3]>(pk).ok()?;
        if kind != "session" || name != "session-art" {
            return None;
        }
        value.pointer("/value/icon_sha256")
    } else if namespace == "core" && table == "core_tasks" {
        value.pointer("/facets/session-art/icon_sha256")
    } else {
        return None;
    };
    icon?.as_str().filter(|s| crate::scrub::is_icon_digest(s))
}

pub(super) fn verify_bytes(sha: &str, len: Option<usize>, bytes: &[u8]) -> Result<(), String> {
    if len.is_some_and(|n| n != bytes.len()) || crate::hex_encode(&Sha256::digest(bytes)) != sha {
        return Err("relay blob failed integrity check".into());
    }
    Ok(())
}

fn answer_revision(op: &SyncOp) -> Option<&str> {
    if op.namespace != "plugin:forum" {
        return None;
    }
    match op.table.as_str() {
        "answer_revisions" => Some(&op.pk),
        "questions" | "decisions" => op.envelope["answer_revision_id"].as_str(),
        _ => None,
    }
}

fn related(a: &SyncOp, b: &SyncOp) -> bool {
    if a.namespace != "plugin:forum" || b.namespace != "plugin:forum" {
        return false;
    }
    answer_revision(a).is_some_and(|id| Some(id) == answer_revision(b))
        || (a.table == "decisions"
            && b.table == "questions"
            && b.envelope["promoted_decision_id"].as_str() == Some(&a.pk))
        || (a.table == "threads"
            && b.table == "posts"
            && b.envelope["thread_id"].as_str() == Some(&a.pk))
}

#[cfg(test)]
pub(super) fn make_push(
    db: &VaporStore,
    device: &str,
    cursor: i64,
) -> Result<SyncPushRequest, String> {
    pack_push(db, device, cursor, db.pending_outbox_ops(PAGE + LOOKAHEAD)?)
}

pub(super) fn pack_push(
    db: &VaporStore,
    device: &str,
    cursor: i64,
    mut candidates: Vec<SyncOp>,
) -> Result<SyncPushRequest, String> {
    let mut request = SyncPushRequest {
        device_id: device.into(),
        watermark_seq: cursor,
        ops: vec![],
    };
    let (Some(first), Some(last)) = (candidates.first(), candidates.last()) else {
        return Ok(request);
    };
    let compact = db.compact_seqs(first.local_seq, last.local_seq)?;
    let mut bytes = serde_json::to_vec(&request)
        .map_err(|e| e.to_string())?
        .len();
    let mut examined = 0;
    let now = crate::now_ms_system() / 1000;
    for group in candidates.chunk_by_mut(related) {
        examined += group.len();
        if examined > PAGE {
            break;
        }
        let mut delta = group.len() - usize::from(request.ops.is_empty());
        let mut reason = None;
        for op in &mut *group {
            // Only this packer can turn a reviewed value into a reference.
            // A stored pointer could name bytes belonging to a different edit.
            if !matches!(sync_blobs::column_refs(&op.envelope), Ok(refs) if refs.is_empty()) {
                reason = Some("invalid queued blob reference");
                break;
            }
            if !sync_blobs::externalize_row(db, op, now, compact.contains(&op.local_seq))? {
                reason = Some("exceeds relay limit");
                break;
            }
            delta += serde_json::to_vec(&op).map_err(|e| e.to_string())?.len();
        }
        if let Some(reason) = reason {
            db.defer_group(group, reason)?;
            continue;
        }
        if bytes + delta > MAX_PUSH {
            if request.ops.is_empty() {
                db.defer_group(group, "exceeds relay limit")?;
                continue;
            }
            break;
        }
        bytes += delta;
        request.ops.extend_from_slice(group);
    }
    Ok(request)
}

enum Failure {
    Retry(String),
    Refused(&'static str, Option<i64>),
    TooLarge(Option<i64>),
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self::Retry(error)
    }
}

fn refusal(error: String) -> Failure {
    let (message, seq) = match error.split_once(" localSeq=") {
        Some((message, n))
            if let Ok(seq) = n.parse::<i64>()
                && seq > 0 =>
        {
            (message, Some(seq))
        }
        _ => (error.as_str(), None),
    };
    match message.to_ascii_lowercase().as_str() {
        "relay returned http 400" | "relay returned http 422" => {
            Failure::Refused("relay rejected this edit", seq)
        }
        "relay returned http 409 append_only_violation" => {
            Failure::Refused("immutable record differs", seq)
        }
        "relay returned http 413" | "relay returned http 413 use_blob_storage" => {
            Failure::TooLarge(seq)
        }
        _ => Failure::Retry(error),
    }
}

async fn publish(
    client: &impl ReplicaTransport,
    db: &VaporStore,
    request: &SyncPushRequest,
    uploaded: &mut BTreeSet<(String, Option<usize>)>,
    permit: &Permit,
) -> Result<(), Failure> {
    for (i, op) in request.ops.iter().enumerate() {
        let mut refs = sync_blobs::column_refs(&op.envelope)?
            .into_iter()
            .map(|r| (r.sha256, Some(r.bytes)))
            .collect::<Vec<_>>();
        if let Some(sha) = icon_digest(&op.namespace, &op.table, &op.pk, &op.envelope) {
            refs.push((sha.to_owned(), None));
        }
        for (sha, len) in refs {
            let reference = (sha.clone(), len);
            if uploaded.contains(&reference) {
                continue;
            }
            let blob = db.get_blob(&sha)?.ok_or(Failure::Refused(
                "missing outgoing blob",
                Some(op.local_seq),
            ))?;
            let expected_mime = if len.is_some() {
                "application/json"
            } else {
                "image/png"
            };
            if blob.mime != expected_mime {
                return Err(Failure::Refused(
                    "blob metadata differs",
                    Some(op.local_seq),
                ));
            }
            verify_bytes(&sha, len, &blob.data)
                .map_err(|_| Failure::Refused("damaged outgoing blob", Some(op.local_seq)))?;
            permit.check_blob(db, &request.ops[..i], op)?;
            client
                .call(
                    "PUT",
                    &format!("/api/relay/v1/blobs/{sha}"),
                    blob.data,
                    &blob.mime,
                )
                .await
                .map_err(|err| {
                    // The upload belongs to this edit. A PUT response cannot
                    // identify some other sequence as the one to set aside.
                    let seq = Some(op.local_seq);
                    if err == "relay returned HTTP 409 BLOB_METADATA_MISMATCH" {
                        return Failure::Refused("blob metadata differs", seq);
                    }
                    if err == "relay returned HTTP 409 BLOB_REPAIR_REQUIRED" {
                        return Failure::Refused(
                            "keep the local copy and contact support for blob repair",
                            seq,
                        );
                    }
                    match refusal(err) {
                        Failure::Refused(reason, _) => Failure::Refused(reason, seq),
                        Failure::TooLarge(_) => Failure::Refused("blob exceeds relay limit", seq),
                        transient => transient,
                    }
                })?;
            uploaded.insert(reference);
        }
    }
    let raw = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    permit.check(db, &request.ops)?;
    let body = client
        .call("POST", "/api/relay/v1/sync/push", raw, "application/json")
        .await
        .map_err(|err| {
            if err == "relay returned HTTP 409 BLOB_NOT_READY" {
                // The absent bytes can belong to an unchanged field. Split
                // the batch to find its owner, even if the reply names a row.
                Failure::Refused("retry after the missing object is restored", None)
            } else {
                refusal(err)
            }
        })?;
    let ack: SyncPushResponse = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    db.record_outcomes(request, &ack)?;
    Ok(())
}

fn split_at(ops: &[SyncOp]) -> Option<usize> {
    (1..ops.len())
        .filter(|&i| !related(&ops[i - 1], &ops[i]))
        .min_by_key(|i| i.abs_diff(ops.len() / 2))
}

pub(super) async fn push(
    client: &impl ReplicaTransport,
    db: &VaporStore,
    device: &str,
    cursor: i64,
) -> Result<(), String> {
    let Some(permit) = Permit::begin(db)? else {
        return Ok(());
    };
    let candidates = db.pending_ops(PAGE + LOOKAHEAD, permit.reviewed())?;
    let request = pack_push(db, device, cursor, candidates)?;
    if request.ops.is_empty() {
        return Ok(());
    }
    let mut stack = vec![request];
    let mut uploaded = BTreeSet::new();
    // Limit bad input to a bounded amount of work per exchange. Unsent groups
    // remain queued and the pull still runs.
    for _ in 0..MAX_ATTEMPTS {
        let Some(mut request) = stack.pop() else {
            break;
        };
        let failure = match publish(client, db, &request, &mut uploaded, &permit).await {
            Ok(()) => continue,
            Err(Failure::Retry(error)) => return Err(error),
            Err(failure) => failure,
        };
        let failed_seq = match &failure {
            Failure::Refused(_, seq) | Failure::TooLarge(seq) => *seq,
            Failure::Retry(_) => None,
        };
        if let Some(seq) = failed_seq {
            let group = request
                .ops
                .chunk_by(related)
                .find(|group| group.iter().any(|op| op.local_seq == seq))
                .ok_or("invalid rejected sync sequence")?;
            let first = group[0].local_seq;
            let last = group[group.len() - 1].local_seq;
            let mut remaining = Vec::new();
            request.ops.retain(|op| {
                if (first..=last).contains(&op.local_seq) {
                    return true;
                }
                remaining.push(op.clone());
                false
            });
            if !remaining.is_empty() {
                stack.push(SyncPushRequest {
                    device_id: device.into(),
                    watermark_seq: cursor,
                    ops: remaining,
                });
            }
        } else if let Some(mid) = split_at(&request.ops) {
            let later = request.ops.split_off(mid);
            stack.push(SyncPushRequest {
                device_id: device.into(),
                watermark_seq: cursor,
                ops: later,
            });
            stack.push(request);
            continue;
        }
        let reason = match failure {
            Failure::Refused(reason, _) => reason,
            Failure::TooLarge(_) => {
                // The winning row may include unseen siblings. Persist this choice
                // before trying it, so a lost response replays the same bytes.
                let before = request.ops.clone();
                for op in &mut request.ops {
                    sync_blobs::externalize_row(db, op, crate::now_ms_system() / 1000, true)?;
                }
                if request.ops != before {
                    db.compact_ops(&request.ops)?;
                    stack.push(request);
                    continue;
                }
                "exceeds relay limit"
            }
            Failure::Retry(error) => return Err(error),
        };
        db.defer_group(&request.ops, reason)?;
    }
    Ok(())
}
