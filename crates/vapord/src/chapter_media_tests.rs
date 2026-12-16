// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

fn query() -> TurnQuery {
    TurnQuery {
        host_id: "desk".into(),
        task_id: "work".into(),
        session_id: "session".into(),
        trail_session_id: "codex:22635b11502532f4bbc60355".into(),
        turn: 2,
        exchange_id: "e_22635b11502532f4bbc60355".into(),
    }
}

fn source() -> serde_json::Value {
    let q = query();
    json!({
        "action":"ready", "session_id":q.trail_session_id, "turn":q.turn,
        "exchange_id":q.exchange_id, "source_revision":"a".repeat(64), "status":"Completed",
        "segments":[{"prompt":"must never appear","final_reply":"First"},
            {"final_reply":"Second","attachments":[{"id":"f".repeat(64),"kind":"image","label":"Sketch"}]}]
    })
}

// spec[verify summary.media.context] spec[verify summary.reader.recovery]
#[tokio::test]
async fn originals_keep_order_and_media_without_prompts_or_earlier_bindings() {
    let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
    let query = query();
    let read =
        |value: &serde_json::Value| serde_json::from_value::<Original>(value.clone()).unwrap();
    let original = read(&source()).report(&state, &query).await.unwrap();
    assert_eq!(original.response, "First\n\nSecond");
    assert_eq!(original.attachments[0].label, "Sketch");
    assert!(
        !serde_json::to_string(&original)
            .unwrap()
            .contains("must never appear")
    );
    let mut only = source();
    only["segments"] = json!([{"attachments":only["segments"][1]["attachments"]}]);
    assert_eq!(
        read(&only).report(&state, &query).await.unwrap().response,
        ""
    );
    let mut long = source();
    long["segments"] = json!([{"final_reply":"é".repeat(32768)}]);
    assert_eq!(
        read(&long)
            .report(&state, &query)
            .await
            .unwrap()
            .response
            .len(),
        65536
    );
    for (key, value) in [
        ("session_id", json!("different")),
        ("exchange_id", json!("other")),
        ("turn", json!(1)),
        ("status", json!("Interrupted")),
        ("action", json!("suppress")),
        ("source_revision", json!("bad")),
        ("segments", json!([{"final_reply":"x".repeat(65537)}])),
        ("segments", json!([{"prompt":"must never appear"}])),
    ] {
        let mut bad = source();
        bad[key] = value;
        assert!(read(&bad).report(&state, &query).await.is_none(), "{key}");
    }
}

// spec[verify summary.media.extract]
#[tokio::test]
async fn attachment_requires_matching_id_revision_and_captured_format() {
    let state = DaemonState::new(vapor_core::RoutingPolicy::default(), None, None);
    let q = query().attachment("a".repeat(64), "f".repeat(64));
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let media = json!({"action":"ready","source_revision":q.expected_revision,
        "id":q.attachment_id,"kind":"image","media_type":"image/png","base64":png});
    let read =
        |value: &serde_json::Value| serde_json::from_value::<Captured>(value.clone()).unwrap();
    assert_eq!(
        read(&media)
            .report(&state, &q, "image")
            .await
            .unwrap()
            .base64,
        png
    );
    assert!(read(&media).report(&state, &q, "diagram").await.is_none());
    for (key, value) in [
        ("id", json!("0".repeat(64))),
        ("source_revision", json!("0".repeat(64))),
        ("action", json!("unavailable")),
        ("media_type", json!("image/jpeg")),
        ("kind", json!("diagram")),
        ("base64", json!("!!!!")),
        ("base64", json!(STANDARD.encode("file:///private/path"))),
    ] {
        let mut bad = media.clone();
        bad[key] = value;
        assert!(
            read(&bad).report(&state, &q, "image").await.is_none(),
            "{key}"
        );
    }
    let mut diagram = media;
    diagram["kind"] = json!("diagram");
    diagram["media_type"] = json!("text/vnd.mermaid");
    diagram["base64"] = json!(STANDARD.encode("graph TD\nA-->B"));
    assert!(read(&diagram).report(&state, &q, "diagram").await.is_some());
}
