// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local fallback for an exactly bound, finished turn. Trail checks the
//! indexed group against the protected native source. Never decode prompts,
//! request inference, or write the reply into the task or the history index.

use super::{DaemonState, Path, Turn, pipe, redact};
use crate::trail::revisions::verify_turn;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Reply {
    action: String,
    session_id: String,
    turn: u32,
    exchange_id: String,
    source_revision: String,
    status: String,
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
struct Segment {
    final_reply: Option<String>,
    #[serde(default)]
    attachments: Vec<AttachmentRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentRef {
    id: String,
    kind: String,
    label: String,
}

impl AttachmentRef {
    fn valid(&self) -> bool {
        vapor_proto::session_approval::valid_checkpoint_witness(&self.id)
            && matches!(
                self.kind.as_str(),
                "image" | "video" | "audio" | "diagram" | "document"
            )
            && !self.label.trim().is_empty()
            && self.label.len() <= 384
            && !self.label.chars().any(char::is_control)
    }
}

/// Never serialize this witness. Retain it until the entire batch is ready.
#[derive(Clone)]
pub(super) struct Candidate {
    pub(super) turn: Turn,
    revision: String,
}

impl Candidate {
    pub(super) async fn current(&self, state: &DaemonState, sid: &str) -> bool {
        let (Some(_permit), Some(bin)) =
            (state.chapter_reads().admit(), crate::trail::executable())
        else {
            return false;
        };
        verify_turn(&bin, sid, &self.turn.exchange_id, &self.revision).await
    }
}

impl Reply {
    fn selected(self, sid: &str, latest: &Turn) -> Option<(String, String)> {
        if self.action != "ready"
            || self.session_id != sid
            || self.turn == 0
            || self.turn != latest.turn
            || self.exchange_id != latest.exchange_id
            || self.status != "Completed"
            || !vapor_proto::session_approval::valid_checkpoint_witness(&self.source_revision)
            || self.segments.len() > 32
        {
            return None;
        }
        // A successful native image generation can be the entire final
        // answer. Keep the result reachable from the compact reader without
        // fetching any payload or treating a prompt as its caption.
        let attachments: Vec<_> = self.segments.iter().flat_map(|s| &s.attachments).collect();
        if attachments.len() > 32 || attachments.iter().any(|a| !a.valid()) {
            return None;
        }
        let answer = self
            .segments
            .iter()
            .rev()
            .filter_map(|segment| segment.final_reply.as_ref())
            .find(|reply| !reply.trim().is_empty())
            .map_or("", String::as_str);
        let line = if crate::trail::prefer_attachment_caption(sid, answer, !attachments.is_empty())
        {
            // A generated image can precede the only descriptive caption.
            let label = &attachments
                .iter()
                .find(|a| !a.kind.eq_ignore_ascii_case(&a.label))
                .or_else(|| attachments.first())?
                .label;
            if attachments.len() == 1 {
                label.clone()
            } else {
                format!("{} attachments · {label}", attachments.len())
            }
        } else if !answer.is_empty() {
            answer.to_owned()
        } else {
            return None;
        };
        Some((self.source_revision, line))
    }
}

pub(super) async fn read(
    state: &DaemonState,
    bin: &Path,
    sid: &str,
    latest: &Turn,
) -> Option<Candidate> {
    let selection = json!({"session_id":sid,"exchange_id":latest.exchange_id});
    let body = serde_json::to_vec(&selection).ok()?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("summary-input");
    let bytes = pipe(cmd, Some(&body), 512 * 1024).await?;
    let selected: Reply = serde_json::from_slice(&bytes).ok()?;
    let (revision, full) = selected.selected(sid, latest)?;
    Some(Candidate {
        turn: Turn {
            turn: latest.turn,
            exchange_id: latest.exchange_id.clone(),
            summary: shorten(state, full).await?,
        },
        revision,
    })
}

pub(super) async fn shorten(state: &DaemonState, mut full: String) -> Option<String> {
    // A registered value may cross the character limit. Check it in full
    // before shortening, then check the words produced by Markdown reduction.
    if full.len() > 64 * 1024 || !redact(state, &mut full).await {
        return None;
    }
    let mut line = vapor_core::activity::shorten_message(&full);
    if !redact(state, &mut line).await {
        return None;
    }
    let line = line
        .split_whitespace()
        .take(40)
        .collect::<Vec<_>>()
        .join(" ");
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_only_the_last_reply_of_the_same_completed_turn() {
        let sid = "codex:22635b11502532f4bbc60355";
        let latest = Turn {
            turn: 2,
            exchange_id: "e_d35feae92c11e24f6860abed".into(),
            summary: "Completed.".into(),
        };
        let row = json!({
            "action":"ready","session_id":sid,"turn":2,"exchange_id":latest.exchange_id,
            "source_revision":"a".repeat(64),"status":"Completed",
            "segments":[{"prompt":"Run checks.","final_reply":"Started."},{"prompt":"Finish.","final_reply":"Passed."},{}]
        });
        let select = |data| {
            serde_json::from_value::<Reply>(data)
                .ok()?
                .selected(sid, &latest)
        };
        assert_eq!(
            select(row.clone()),
            Some(("a".repeat(64), "Passed.".to_owned()))
        );
        let mut media = row.clone();
        let image = json!({"id":"c".repeat(64),"kind":"image","label":"Garden at dusk"});
        media["segments"] = json!([{"prompt":"Draw a garden.","attachments":[image]}]);
        assert_eq!(select(media.clone()).unwrap().1, "Garden at dusk");
        media["segments"][0]["final_reply"] = json!("Unable to render here.");
        assert_eq!(select(media.clone()).unwrap().1, "Garden at dusk");
        let mut missing = media.clone();
        missing["segments"][0]["attachments"] = json!([]);
        assert_eq!(select(missing).unwrap().1, "Unable to render here.");
        let prose = "Unable to render here. Use the print edition.";
        media["segments"][0]["final_reply"] = json!(prose);
        assert_eq!(select(media.clone()).unwrap().1, prose);
        assert!(!crate::trail::prefer_attachment_caption(
            "claude:22635b11502532f4bbc60355",
            "Unable to render here.",
            true
        ));
        media["segments"][0]["attachments"][0]["id"] = json!("invalid");
        assert_eq!(select(media), None);
        for (key, replacement) in [
            ("action", json!("suppress")),
            ("action", json!("unavailable")),
            ("session_id", json!("other")),
            ("turn", json!(1)),
            ("exchange_id", json!("another")),
            ("source_revision", json!("bad")),
            ("status", json!("Interrupted")),
            ("segments", json!([{"prompt":"Finish."}])),
            ("segments", json!(vec![json!({"final_reply":"test"}); 33])),
        ] {
            let mut input = row.clone();
            input[key] = replacement;
            assert_eq!(select(input), None, "{key}");
        }
    }

    #[tokio::test]
    async fn keep_only_a_short_scrubbed_first_paragraph() {
        let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
        let excerpt = shorten(&state, "**Passed** both checks.\n\nMore notes.".into())
            .await
            .unwrap();
        assert_eq!(excerpt, "Passed both checks.");
        let many = shorten(&state, "a ".repeat(65)).await.unwrap();
        assert_eq!(many.split_whitespace().count(), 40);
        assert!(shorten(&state, "a".repeat(64 * 1024 + 1)).await.is_none());
    }
}
