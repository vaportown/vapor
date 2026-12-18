// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run the real history routes with the verified reader from the extracted archive.

use super::{LISTEN, TOKEN};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{fs, io::Write, path::Path, process::Stdio, time::Duration};
use tower::ServiceExt;

const SOURCE: &str = ".claude/projects/sample/12345678-4321-4000-8000-123456789abc.jsonl";

async fn trail(binary: &Path, args: &[&str]) -> Vec<u8> {
    let mut child = tokio::process::Command::new(binary);
    child
        .arg("trail")
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), child.output())
        .await
        .expect("Trail exceeded the package deadline")
        .unwrap();
    assert!(
        out.status.success(),
        "vapor trail failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[cfg(windows)]
fn real_wal_reopens_while_a_profile_owns_the_database_name() {
    use vapor_os::private_file::profile;
    let home = tempfile::tempdir().unwrap();
    let db = vapor_os::paths::default_vapor_db_path(home.path());
    {
        let _profile = profile::acquire(home.path(), None).unwrap();
        let conn = vapor_store::sqlite_ffi::open_raw_for_tests(&db).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        conn.execute_batch("CREATE TABLE test(id INT); INSERT INTO test VALUES(7);")
            .unwrap();
        let other = vapor_store::sqlite_ffi::open_raw_for_tests(&db).unwrap();
        assert_eq!(
            other
                .query_row("SELECT id FROM test", [], |r| r.get::<_, i32>(0))
                .unwrap(),
            7
        );
    }
    let _profile = profile::acquire(home.path(), None).unwrap();
    let conn = vapor_store::sqlite_ffi::open_raw_for_tests(&db).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(
        conn.query_row("SELECT id FROM test", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        7
    );
    println!("Reopened a Windows WAL database under the held private profile.");
}

pub(super) async fn prepare(binary: &Path) {
    #[cfg(windows)]
    real_wal_reopens_while_a_profile_owns_the_database_name();
    // This example links the production host router. It and the CLI must see
    // the exact same installed sibling. Never look for Trail on PATH.
    let reader = vapor_providers::trail::executable_path().unwrap();
    assert_eq!(
        reader.parent().unwrap().canonicalize().unwrap(),
        binary.parent().unwrap().canonicalize().unwrap()
    );
    let version = vapor_providers::trail::EXECUTABLE
        .strip_prefix("vapor-trail-")
        .unwrap();
    let stdout = trail(binary, &["--version"]).await;
    assert_eq!(
        String::from_utf8(stdout).unwrap().trim(),
        format!("vapor-trail {version}")
    );
    let path = Path::new(SOURCE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let data = include_str!("mixed-reply-source.jsonl").replace("\r\n", "\n");
    assert!(data.contains("HiddenPrivateJasmine618"));
    fs::File::create_new(path)
        .unwrap()
        .write_all(data.as_bytes())
        .unwrap();
    let stats = trail(binary, &["sync", "--claude", SOURCE]).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&stats).unwrap()["indexed"],
        1
    );
}

async fn read(
    app: &Router,
    token: &str,
    source: &Value,
    media: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let query = [
        "host_id",
        "session_id",
        "task_id",
        "trail_session_id",
        "exchange_id",
    ]
    .map(|key| format!("{key}={}", source[key].as_str().unwrap()))
    .join("&");
    let path = if let Some(id) = media {
        let revision = source["source_revision"].as_str().unwrap();
        format!(
            "/v1/history/attachment?turn=1&{query}&attachment_id={id}&expected_revision={revision}"
        )
    } else {
        format!("/v1/history/turn?turn=1&{query}")
    };
    let req = Request::builder()
        .uri(path)
        .header("host", LISTEN)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains("HiddenPrivateJasmine618"));
        (status, body.to_vec())
    })
    .await
    .expect("history did not answer")
}

async fn history(app: &Router, source: &Value, media: Option<&str>) -> Value {
    let (status, body) = read(app, TOKEN, source, media).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_slice(&body).unwrap()
}

pub(super) async fn verify(app: &Router, reply: &Value) {
    let (status, _) = read(app, "wrong-token", &reply["turn"], None).await;
    assert!(matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
    ));
    assert_eq!(history(app, &reply["turn"], None).await, reply["turn"]);
}

async fn recover(binary: &Path, app: &Router, original: &Value) {
    // Keep the turn but retire the audio. A stale PDF request must be denied
    // even though that PDF is still present in the new revision.
    let data = fs::read_to_string(SOURCE).unwrap();
    let (prompt, answer) = data.split_once('\n').unwrap();
    let mut message: Value = serde_json::from_str(answer).unwrap();
    let blocks = message["message"]["content"].as_array_mut().unwrap();
    assert_eq!(blocks.remove(2)["inlineData"]["mimeType"], "audio/wav");
    let payloads = [
        blocks[2]["inlineData"]["data"].as_str().unwrap().to_owned(),
        blocks[3]["inlineData"]["data"].as_str().unwrap().to_owned(),
        STANDARD.encode(b"graph LR\nA-->B\n"),
        blocks[5]["image_url"]
            .as_str()
            .unwrap()
            .strip_prefix("data:image/png;base64,")
            .unwrap()
            .to_owned(),
    ];
    fs::write(SOURCE, format!("{prompt}\n{message}\n")).unwrap();
    trail(binary, &["sync", "--claude", SOURCE]).await;
    let id = |index: usize| original["attachments"][index]["id"].as_str().unwrap();
    let stale = history(app, original, Some(id(1))).await;
    assert_eq!(stale["state"], "unavailable");
    assert!(stale.get("base64").is_none());
    let fresh = history(app, original, None).await;
    let mut expected = original.clone();
    expected["attachments"].as_array_mut().unwrap().remove(0);
    assert_ne!(fresh["source_revision"], original["source_revision"]);
    expected["source_revision"] = fresh["source_revision"].clone();
    assert_eq!(fresh, expected);
    let missing = history(app, &fresh, Some(id(0))).await;
    assert_eq!(missing["state"], "unavailable");
    assert!(missing.get("base64").is_none());
    let survivors = fresh["attachments"].as_array().unwrap();
    assert_eq!(survivors.len(), payloads.len());
    for (item, payload) in survivors.iter().zip(payloads) {
        let reply = history(app, &fresh, item["id"].as_str()).await;
        assert_eq!(reply["state"], "ready");
        assert_eq!(reply["id"], item["id"]);
        assert_eq!(reply["kind"], item["kind"]);
        assert_eq!(reply["source_revision"], fresh["source_revision"]);
        assert_eq!(reply["base64"], payload);
    }
    println!("Withdrew audio and reopened the exact PDF, video, diagram and image.");
}

pub(super) async fn withdraw(binary: &Path, app: &Router, reply: &Value) {
    recover(binary, app, &reply["turn"]).await;
    fs::remove_file(SOURCE).unwrap();
    let withheld = history(app, &reply["turn"], None).await;
    assert_eq!(withheld["state"], "unavailable");
    assert!(
        withheld.get("attachments").is_none()
            && withheld.get("response").is_none()
            && !withheld.to_string().contains("Published.")
    );
    println!("The packaged Trail reader withheld the selected reply after withdrawal.");
}
