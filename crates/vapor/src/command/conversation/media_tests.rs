// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{AttachmentReport, Preview, TurnQuery, save_attachment};
use base64::{Engine, engine::general_purpose::STANDARD};

// spec[verify summary.media.render] spec[verify markdown.client.every-form]
#[test]
fn a_saved_copy_preserves_every_supported_turn_format() {
    let formats = [
        ("image", "image/png", "png"),
        ("image", "image/jpeg", "jpg"),
        ("image", "image/webp", "webp"),
        ("image", "image/gif", "gif"),
        ("image", "image/avif", "avif"),
        ("video", "video/mp4", "mp4"),
        ("video", "video/webm", "webm"),
        ("video", "video/quicktime", "mov"),
        ("audio", "audio/mp4", "m4a"),
        ("audio", "audio/mpeg", "mp3"),
        ("audio", "audio/wav", "wav"),
        ("audio", "audio/ogg", "ogg"),
        ("document", "application/pdf", "pdf"),
        ("diagram", "text/vnd.mermaid", "mmd"),
        ("diagram", "application/vnd.vapor.diagram+json", "json"),
        ("diagram", "image/svg+xml", "svg"),
    ];
    let folder = tempfile::tempdir().unwrap();
    for provider in ["codex", "claude", "antigravity"] {
        let turn = TurnQuery {
            host_id: "studio".into(),
            task_id: "draft".into(),
            session_id: "wrapping".into(),
            trail_session_id: format!("{provider}:{}", "1".repeat(24)),
            turn: 7,
            exchange_id: format!("e_{}", "2".repeat(24)),
        };
        for (index, (kind, mime, ext)) in formats.iter().copied().enumerate() {
            let payload = format!("{provider}\0{mime}\n");
            let selected = turn.attachment("a".repeat(64), format!("{index:064x}"));
            let mut report = AttachmentReport {
                state: "ready".into(),
                host_id: turn.host_id.clone(),
                task_id: turn.task_id.clone(),
                session_id: turn.session_id.clone(),
                trail_session_id: turn.trail_session_id.clone(),
                turn: turn.turn,
                exchange_id: turn.exchange_id.clone(),
                source_revision: selected.expected_revision.clone(),
                id: selected.attachment_id.clone(),
                kind: kind.into(),
                media_type: mime.into(),
                base64: STANDARD.encode(&payload),
            };
            assert!(selected.accepts(&report));
            let Some(Preview::Saved(label)) = save_attachment(&report, folder.path()) else {
                panic!("copy unavailable for {mime}");
            };
            let name = label.strip_prefix("Saved ./").unwrap();
            assert!(name.starts_with("vapor-") && name.ends_with(&format!(".{ext}")));
            let path = folder.path().join(name);
            assert_eq!(std::fs::read(&path).unwrap(), payload.as_bytes());
            report.kind = "other".into();
            assert!(!selected.accepts(&report));
            assert!(
                save_attachment(&report, folder.path()).is_none(),
                "unexpected {mime} copy"
            );
        }
    }
    assert_eq!(
        std::fs::read_dir(folder.path()).unwrap().count(),
        formats.len() * 3
    );
}
