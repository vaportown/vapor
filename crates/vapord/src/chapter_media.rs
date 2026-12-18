// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read one final reply or captured attachment through the local person transport.
//! Never recover a path from a transcript or store the result in session state.

use super::{
    ChapterQuery, DaemonState, Extension, Guard, HeaderMap, Json, Origin, Path, Query, Response,
    State, StatusCode, binding, header, history, lane, pipe, redact, refusal, unavailable,
};
use crate::trail::revisions::verify_turn;
use axum::response::IntoResponse;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use vapor_proto::chapters::{
    AttachmentQuery, AttachmentRef, AttachmentReport, MAX_ATTACHMENT_BYTES, MAX_ORIGINAL_BYTES,
    TurnQuery, TurnReport,
};

#[derive(Deserialize)]
struct Original {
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

impl Original {
    async fn report(self, state: &DaemonState, q: &TurnQuery) -> Option<TurnReport> {
        if self.action != "ready"
            || self.status != "Completed"
            || self.segments.len() > 32
            || self.session_id != q.trail_session_id
            || self.turn != q.turn
            || self.exchange_id != q.exchange_id
        {
            return None;
        }
        let mut response = String::new();
        let mut attachments = Vec::new();
        for segment in self.segments {
            if let Some(text) = segment.final_reply.filter(|s| !s.trim().is_empty()) {
                if !response.is_empty() {
                    response.push_str("\n\n");
                }
                response.push_str(&text);
            }
            attachments.extend(segment.attachments);
        }
        if response.len() > MAX_ORIGINAL_BYTES
            || attachments.len() > 32
            || !redact(state, &mut response).await
        {
            return None;
        }
        for item in &mut attachments {
            if !item.valid() || !redact(state, &mut item.label).await {
                return None;
            }
        }
        let report = TurnReport {
            state: "ready".into(),
            host_id: q.host_id.clone(),
            task_id: q.task_id.clone(),
            session_id: q.session_id.clone(),
            trail_session_id: self.session_id,
            turn: self.turn,
            exchange_id: self.exchange_id,
            source_revision: self.source_revision,
            response,
            attachments,
        };
        q.accepts(&report).then_some(report)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Captured {
    action: String,
    source_revision: String,
    id: String,
    kind: String,
    media_type: String,
    base64: String,
}

impl Captured {
    async fn report(
        self,
        state: &DaemonState,
        q: &AttachmentQuery,
        kind: &str,
    ) -> Option<AttachmentReport> {
        if self.kind != kind {
            return None;
        }
        let report = AttachmentReport {
            state: self.action,
            host_id: q.host_id.clone(),
            task_id: q.task_id.clone(),
            session_id: q.session_id.clone(),
            trail_session_id: q.trail_session_id.clone(),
            turn: q.turn,
            exchange_id: q.exchange_id.clone(),
            source_revision: self.source_revision,
            id: self.id,
            kind: self.kind,
            media_type: self.media_type,
            base64: self.base64,
        };
        if !q.accepts(&report) {
            return None;
        }
        let bytes = STANDARD.decode(&report.base64).ok()?;
        if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
            return None;
        }
        if kind == "diagram" {
            // Never return the unfiltered bytes of a protected text diagram.
            let mut text = String::from_utf8(bytes).ok()?;
            if text.len() > MAX_ORIGINAL_BYTES
                || text.trim().is_empty()
                || !redact(state, &mut text).await
                || STANDARD.encode(text) != report.base64
            {
                return None;
            }
        } else if !signature(&report.media_type, &bytes) {
            return None;
        }
        Some(report)
    }
}

// The viewer must also decode with resource limits and keep active content inert.
fn signature(media_type: &str, data: &[u8]) -> bool {
    let tag = |offset: usize, value: &[u8]| data.get(offset..offset + value.len()) == Some(value);
    match media_type {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(b"\xff\xd8\xff"),
        "image/webp" => tag(0, b"RIFF") && tag(8, b"WEBP"),
        "image/gif" => tag(0, b"GIF87a") || tag(0, b"GIF89a"),
        "image/avif" => tag(4, b"ftypavif") || tag(4, b"ftypavis"),
        "application/pdf" => tag(0, b"%PDF-"),
        "audio/wav" => tag(0, b"RIFF") && tag(8, b"WAVE"),
        "audio/mpeg" => {
            tag(0, b"ID3")
                || data.starts_with(&[0xff]) && data.get(1).is_some_and(|b| b & 0xe0 == 0xe0)
        }
        "audio/ogg" => tag(0, b"OggS"),
        "video/webm" => tag(0, b"\x1a\x45\xdf\xa3"),
        "video/mp4" | "video/quicktime" | "audio/mp4" => tag(4, b"ftyp"),
        _ => false,
    }
}

// spec[impl summary.media.extract] spec[impl summary.media.context]
async fn read<T: serde::de::DeserializeOwned>(
    bin: &Path,
    q: &TurnQuery,
    media: Option<&AttachmentQuery>,
) -> Option<T> {
    let mut cmd = tokio::process::Command::new(bin);
    let mut request = json!({"session_id":q.trail_session_id,"exchange_id":q.exchange_id});
    let limit = if let Some(media) = media {
        cmd.arg("summary-attachment");
        request["attachment_id"] = json!(media.attachment_id);
        request["expected_revision"] = json!(media.expected_revision);
        MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 + 1024
    } else {
        cmd.arg("summary-input");
        512 * 1024
    };
    let input = serde_json::to_vec(&request).ok()?;
    let bytes = pipe(cmd, Some(&input), limit as u64).await?;
    serde_json::from_slice(&bytes).ok()
}

// spec[impl summary.reader.recovery] spec[impl session.timeline.not-stored]
async fn fetch(
    state: &DaemonState,
    q: &TurnQuery,
    media: Option<&AttachmentQuery>,
) -> Result<Response, &'static str> {
    if q.host_id != state.host_id().0 {
        return Err("scope_changed");
    }
    let query = ChapterQuery {
        host_id: q.host_id.clone(),
        task_id: q.task_id.clone(),
        session_id: Some(q.session_id.clone()),
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    let selected = binding(state, &query)
        .await
        .map_err(|_| "host_unavailable")?
        .ok_or("source_unavailable")?;
    if selected.0.wrapper.as_ref() != Some(&q.session_id) || selected.1 != q.trail_session_id {
        return Err("scope_changed");
    }
    let Some(_permit) = state.chapter_reads().admit() else {
        return Err("reader_busy");
    };
    let path = state
        .database_path()
        .map(|db| history::path(&db))
        .ok_or("host_unavailable")?;
    let snapshot = || lane(path.clone(), q.host_id.clone(), q.trail_session_id.clone());
    let before = snapshot()
        .await
        .map_err(|_| "host_unavailable")?
        .ok_or("withheld")?;
    if before.exclusions {
        return Err("withheld");
    }
    let bin = crate::trail::executable().ok_or("reader_unavailable")?;
    let original = read::<Original>(&bin, q, None)
        .await
        .ok_or("source_unavailable")?
        .report(state, q)
        .await
        .ok_or("withheld")?;
    let revision = original.source_revision.clone();
    if before
        .key
        .get(q.turn as usize - 1)
        .is_some_and(|row| row.exchange_id != q.exchange_id || row.expected_revision != revision)
    {
        return Err("source_changed");
    }
    let cache = [(header::CACHE_CONTROL, "no-store")];
    let report = if let Some(media) = media {
        let reference = original
            .attachments
            .iter()
            .find(|item| item.id == media.attachment_id)
            .filter(|_| media.expected_revision == revision)
            .ok_or("source_changed")?;
        let item = read::<Captured>(&bin, q, Some(media))
            .await
            .ok_or("source_unavailable")?
            .report(state, media, &reference.kind)
            .await
            .ok_or("withheld")?;
        (cache, Json(item)).into_response()
    } else {
        (cache, Json(original)).into_response()
    };
    if !verify_turn(&bin, &selected.1, &q.exchange_id, &revision).await {
        return Err("source_changed");
    }
    if !matches!(binding(state,&query).await, Ok(Some(current)) if current==selected)
        || !matches!(snapshot().await,Ok(Some(after)) if !after.exclusions && after.key==before.key)
    {
        return Err("scope_changed");
    }
    Ok(report)
}

type Access = (State<DaemonState>, Extension<Arc<Guard>>, Origin, HeaderMap);

async fn respond(
    (State(state), Extension(guard), peer, headers): Access,
    query: &TurnQuery,
    media: Option<&AttachmentQuery>,
) -> Response {
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    if !query.valid() || media.is_some_and(|m| !m.valid()) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let result = fetch(&state, query, media).await;
    if let Some(denied) = refusal(&state, &guard, &headers, peer) {
        return denied;
    }
    result.unwrap_or_else(unavailable)
}

pub(crate) async fn turn(access: Access, Query(q): Query<TurnQuery>) -> Response {
    respond(access, &q, None).await
}

pub(crate) async fn attachment(access: Access, Query(q): Query<AttachmentQuery>) -> Response {
    respond(access, &q.turn_query(), Some(&q)).await
}

#[cfg(test)]
#[path = "chapter_media_tests.rs"]
mod tests;
