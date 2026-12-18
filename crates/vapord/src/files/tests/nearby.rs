// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

const PERSON: &str = "test-person";
pub(super) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4zyAIAAMSARFS3YtOAAAAAElFTkSuQmCC";

async fn import(
    f: &Fixture,
    task: &vapor_proto::TaskRecord,
    path: &str,
    bytes: &[u8],
) -> (FileId, Value) {
    let (status, _, body) = fetch(
        &f.app,
        Method::POST,
        path,
        Some(PERSON),
        &[OCTET],
        Body::from(bytes.to_vec()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let m: manifest::FileMeta = serde_json::from_slice(&body).unwrap();
    let selection = json!({
        "host":f.state.host_id().0, "task":task.id,"session":"wrapper",
        "provider":task.provider,"created_at_secs":task.created_at_secs,
        "file":m.id, "sha256":m.sha256, "bytes":m.bytes, "mime":m.mime
    });
    (m.id, selection)
}

async fn preview(f: &Fixture, token: &str, payload: &Value, expected: StatusCode) -> Vec<u8> {
    let (status, headers, bytes) = fetch(
        &f.app,
        Method::POST,
        "/v2/files/preview",
        Some(token),
        &[JSON],
        Body::from(payload.to_string()),
    )
    .await;
    assert_eq!(status, expected);
    if status.is_success() {
        assert_eq!(headers["cache-control"], "private, no-store");
        assert_eq!(headers["content-type"], "application/octet-stream");
    } else {
        let refusal: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(refusal.as_object().unwrap().len(), 1);
        assert!(refusal["error"].is_string());
        assert!(!bytes.windows(7).any(|w| w == b"private"));
    }
    bytes
}

// spec[verify files.preview.host-reference]
#[tokio::test]
async fn every_range_requires_the_current_live_selection_and_an_independent_person() {
    let f = Fixture::new();
    let task = f.adopt("wrapper").await;
    let (_, token) = f
        .state
        .tokens()
        .issue("wrapper", "reader")
        .unwrap()
        .unwrap();
    let block = vapor_files::preview::BLOCK_BYTES;
    let mut text = b"private example\n".repeat(block / 16);
    text.extend_from_slice("Résumé".as_bytes());
    let (file, mut selection) = import(&f, &task, INGEST, &text).await;
    preview(&f, PERSON, &selection, StatusCode::FORBIDDEN).await;
    capture::grant_to_session(f.state.clone(), file.clone(), task.id.clone())
        .await
        .unwrap();
    assert!(
        preview(&f, PERSON, &selection, StatusCode::OK)
            .await
            .is_empty()
    );
    selection["index"] = json!(0);
    preview(&f, &token, &selection, StatusCode::FORBIDDEN).await;
    assert_eq!(
        preview(&f, PERSON, &selection, StatusCode::OK).await,
        &text[..block]
    );
    selection["index"] = json!(1);
    assert_eq!(
        preview(&f, PERSON, &selection, StatusCode::OK).await,
        &text[block..]
    );
    for (key, other) in [
        ("host", json!("other")),
        ("task", json!("other")),
        ("session", json!("other")),
        ("provider", json!("claude")),
        ("created_at_secs", json!(task.created_at_secs + 1)),
        ("mime", json!("image/png")),
        ("bytes", json!(1)),
        ("sha256", json!("0".repeat(64))),
        ("index", json!(2)),
    ] {
        let mut changed = selection.clone();
        changed[key] = other;
        preview(&f, PERSON, &changed, StatusCode::FORBIDDEN).await;
    }
    for (key, other) in [("index", Value::Null), ("path", json!("/private/example"))] {
        let mut invalid = selection.clone();
        invalid[key] = other;
        preview(&f, PERSON, &invalid, StatusCode::BAD_REQUEST).await;
    }
    let service = Service::open(&f.state).unwrap();
    assert_eq!(
        service
            .db
            .execute(
                "DELETE FROM local_file_grant WHERE file_id=?1 AND session=?2",
                vapor_os::rusqlite::params![file.as_str(), task.id]
            )
            .unwrap(),
        1
    );
    preview(&f, PERSON, &selection, StatusCode::FORBIDDEN).await;
    selection.as_object_mut().unwrap().remove("index");
    preview(&f, PERSON, &selection, StatusCode::FORBIDDEN).await;
}

// spec[verify files.preview.secret-held]
#[tokio::test]
async fn small_png_round_trip_and_text_screening_before_returning_any_block() {
    let f = Fixture::new();
    let task = f.adopt("wrapper").await;
    let png = STANDARD.decode(PNG).unwrap();
    let image = "/v2/files?kind=image&way=imported&name=point.png&mime=image%2Fpng";
    let (file, mut selection) = import(&f, &task, image, &png).await;
    capture::grant_to_session(f.state.clone(), file, task.id.clone())
        .await
        .unwrap();
    selection["index"] = json!(0);
    assert_eq!(preview(&f, PERSON, &selection, StatusCode::OK).await, png);
    // Markdown import allows this inert example. A paired text preview must
    // screen all of it as page content, even when the viewer asks for block 0.
    let mut body = b"private example\n".repeat(vapor_files::preview::BLOCK_BYTES / 16);
    body.extend_from_slice(b"<script>never</script>");
    let (file, mut selection) = import(&f, &task, INGEST, &body).await;
    capture::grant_to_session(f.state.clone(), file, task.id)
        .await
        .unwrap();
    selection["index"] = json!(0);
    preview(&f, PERSON, &selection, StatusCode::FORBIDDEN).await;
}
