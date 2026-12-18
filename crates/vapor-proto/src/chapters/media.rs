// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Explicit, local requests for an original reply or one captured attachment.
//! These are private reader responses. Never attach them to synchronized records.

use super::{id, valid_trail_id};
use crate::session_approval::valid_checkpoint_witness as digest;
use serde::{Deserialize, Serialize};

pub const ORIGINAL_FEATURE: &str = "history-turn-original-v1";
pub const MAX_ATTACHMENT_BYTES: usize = 12 * 1024 * 1024;
pub const MAX_ORIGINAL_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnQuery {
    pub host_id: String,
    pub task_id: String,
    pub session_id: String,
    pub trail_session_id: String,
    pub turn: u32,
    pub exchange_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentQuery {
    pub host_id: String,
    pub task_id: String,
    pub session_id: String,
    pub trail_session_id: String,
    pub turn: u32,
    pub exchange_id: String,
    pub expected_revision: String,
    pub attachment_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentRef {
    pub id: String,
    pub kind: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnReport {
    pub state: String,
    pub host_id: String,
    pub task_id: String,
    pub session_id: String,
    pub trail_session_id: String,
    pub turn: u32,
    pub exchange_id: String,
    pub source_revision: String,
    pub response: String,
    pub attachments: Vec<AttachmentRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentReport {
    pub state: String,
    pub host_id: String,
    pub task_id: String,
    pub session_id: String,
    pub trail_session_id: String,
    pub turn: u32,
    pub exchange_id: String,
    pub source_revision: String,
    pub id: String,
    pub kind: String,
    pub media_type: String,
    pub base64: String,
}

impl AttachmentRef {
    pub fn valid(&self) -> bool {
        digest(&self.id)
            && matches!(
                self.kind.as_str(),
                "image" | "video" | "audio" | "diagram" | "document"
            )
            && !self.label.trim().is_empty()
            && self.label.len() <= 384
            && !self.label.chars().any(char::is_control)
    }
}

impl TurnQuery {
    pub fn valid(&self) -> bool {
        id(&self.host_id)
            && id(&self.task_id)
            && id(&self.session_id)
            && valid_trail_id(&self.trail_session_id)
            && (1..=8192).contains(&self.turn)
            && self.exchange_id.strip_prefix("e_").is_some_and(|s| {
                s.len() == 24
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
    }

    pub fn attachment(&self, expected_revision: String, attachment_id: String) -> AttachmentQuery {
        AttachmentQuery {
            host_id: self.host_id.clone(),
            task_id: self.task_id.clone(),
            session_id: self.session_id.clone(),
            trail_session_id: self.trail_session_id.clone(),
            turn: self.turn,
            exchange_id: self.exchange_id.clone(),
            expected_revision,
            attachment_id,
        }
    }

    pub fn accepts(&self, reply: &TurnReport) -> bool {
        self.valid()
            && reply.state == "ready"
            && self.host_id == reply.host_id
            && self.task_id == reply.task_id
            && self.session_id == reply.session_id
            && self.trail_session_id == reply.trail_session_id
            && self.turn == reply.turn
            && self.exchange_id == reply.exchange_id
            && digest(&reply.source_revision)
            && reply.response.len() <= MAX_ORIGINAL_BYTES
            && (!reply.response.trim().is_empty() || !reply.attachments.is_empty())
            && reply.attachments.len() <= 32
            && reply.attachments.iter().enumerate().all(|(i, item)| {
                item.valid() && !reply.attachments[..i].iter().any(|old| old.id == item.id)
            })
    }
}

impl AttachmentQuery {
    pub fn turn_query(&self) -> TurnQuery {
        TurnQuery {
            host_id: self.host_id.clone(),
            task_id: self.task_id.clone(),
            session_id: self.session_id.clone(),
            trail_session_id: self.trail_session_id.clone(),
            turn: self.turn,
            exchange_id: self.exchange_id.clone(),
        }
    }

    pub fn valid(&self) -> bool {
        self.turn_query().valid() && digest(&self.expected_revision) && digest(&self.attachment_id)
    }

    pub fn accepts(&self, reply: &AttachmentReport) -> bool {
        self.valid()
            && reply.state == "ready"
            && self.host_id == reply.host_id
            && self.task_id == reply.task_id
            && self.session_id == reply.session_id
            && self.trail_session_id == reply.trail_session_id
            && self.turn == reply.turn
            && self.exchange_id == reply.exchange_id
            && self.expected_revision == reply.source_revision
            && self.attachment_id == reply.id
            && !reply.base64.is_empty()
            && reply.base64.len() <= MAX_ATTACHMENT_BYTES.div_ceil(3) * 4
            && reply.base64.len().is_multiple_of(4)
            && reply.file_suffix().is_some()
    }
}

impl AttachmentReport {
    /// One allowlist for a reply's declared form and its local copy.
    /// No value taken from an attachment label or path is a file name.
    pub fn file_suffix(&self) -> Option<&'static str> {
        Some(match (self.kind.as_str(), self.media_type.as_str()) {
            ("image", "image/png") => ".png",
            ("image", "image/jpeg") => ".jpg",
            ("image", "image/webp") => ".webp",
            ("image", "image/avif") => ".avif",
            ("image", "image/gif") => ".gif",
            ("video", "video/mp4") => ".mp4",
            ("video", "video/webm") => ".webm",
            ("video", "video/quicktime") => ".mov",
            ("audio", "audio/mp4") => ".m4a",
            ("audio", "audio/mpeg") => ".mp3",
            ("audio", "audio/wav") => ".wav",
            ("audio", "audio/ogg") => ".ogg",
            ("document", "application/pdf") => ".pdf",
            ("diagram", "text/vnd.mermaid") => ".mmd",
            ("diagram", "application/vnd.vapor.diagram+json") => ".json",
            ("diagram", "image/svg+xml") => ".svg",
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input() -> serde_json::Value {
        json!({
            "host_id":"desk","task_id":"demo","session_id":"wrap",
            "trail_session_id":"codex:22635b11502532f4bbc60355",
            "turn":1,"exchange_id":"e_22635b11502532f4bbc60355"
        })
    }

    // spec[verify summary.media.context]
    #[test]
    fn require_all_bindings_and_an_exact_source() {
        let query: TurnQuery = serde_json::from_value(input()).unwrap();
        let revision = "0".repeat(64);
        let id = "f".repeat(64);
        let mut reply = input();
        reply["state"] = json!("ready");
        reply["response"] = json!("");
        reply["attachments"] = json!([{"id":id,"kind":"image","label":"Preview"}]);
        reply["source_revision"] = json!(revision);
        let accepts = |report| query.accepts(&serde_json::from_value(report).unwrap());
        assert!(accepts(reply.clone()));
        for (key, replacement) in [
            ("host_id", json!("other")),
            ("task_id", json!("different")),
            ("session_id", json!("different")),
            ("trail_session_id", json!("codex:22635b11502532f4bbc60356")),
            ("exchange_id", json!("e_22635b11502532f4bbc60356")),
            ("turn", json!(2)),
            ("state", json!("unavailable")),
            ("source_revision", json!("bad")),
            ("response", json!("x".repeat(65537))),
            ("attachments", json!([])),
            (
                "attachments",
                json!([reply["attachments"][0], reply["attachments"][0]]),
            ),
        ] {
            let mut changed = reply.clone();
            changed[key] = replacement;
            assert!(!accepts(changed), "{key}");
        }
        let request = query.attachment(revision.clone(), id.clone());
        let mut media = input();
        for (k, v) in [
            ("state", json!("ready")),
            ("id", json!(id)),
            ("kind", json!("image")),
            ("media_type", json!("image/png")),
            ("base64", json!("YQ==")),
            ("source_revision", json!(revision)),
        ] {
            media[k] = v;
        }
        let report: AttachmentReport = serde_json::from_value(media).unwrap();
        assert!(request.accepts(&report));
        let mut wrong = report.clone();
        wrong.source_revision = "a".repeat(64);
        assert!(!request.accepts(&wrong));
        let mut wrong = report.clone();
        wrong.media_type = "video/mp4".into();
        assert!(!request.accepts(&wrong));
        let mut wrong = report;
        wrong.id = "0".repeat(64);
        assert!(!request.accepts(&wrong));
    }
}
