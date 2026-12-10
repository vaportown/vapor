// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use axum::body::Body;
use tower::ServiceExt as _;
use vapor_core::RoutingPolicy;

const VALUE: &str = "vcanary_00112233445566778899aabbccddeeff00112233";
const NEW_VALUE: &str = "vcanary_ffeeddccbbaa99887766554433221100ffeeddcc";

fn b64(text: &str) -> String {
    SecretBytes::copy_of(text.as_bytes())
        .to_base64()
        .to_string()
}

/// A daemon with its store in memory and its local token set in memory: no test here
/// reaches a file of a real install or a platform secret store.
fn daemon(on: bool) -> DaemonState {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("t".into());
    state.set_connections(on);
    state
}

async fn call(
    state: &DaemonState,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(format!("/v2/connections/{path}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let body = if method == "GET" {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let res = crate::http::router(state.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    // No answer of any route ever carries a value or its base64.
    for secret in [VALUE, NEW_VALUE, "vcanary"] {
        assert!(!text.contains(secret), "{path}: {text}");
    }
    assert!(
        !text.contains(&b64(VALUE)) && !text.contains(&b64(NEW_VALUE)),
        "{text}"
    );
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn person(state: &DaemonState, path: &str, body: Value) -> (StatusCode, Value) {
    call(state, "POST", path, Some("t"), body).await
}

fn add_body(name: &str) -> Value {
    json!({
        "name": name,
        "kind": "bearer",
        "hosts": ["API.example.com."],
        "about": "the forge's API",
        "extra_headers": ["X-Api-Version"],
        "value_b64": b64(VALUE),
    })
}

fn store_of(state: &DaemonState) -> Arc<dyn SecretStore> {
    state.connection_store().unwrap()
}

fn tables(state: &DaemonState) -> Vec<String> {
    let db = state.vapor_store().unwrap();
    db.table_names().unwrap()
}

#[tokio::test]
async fn with_the_switch_off_nothing_is_opened_read_or_written() {
    let state = daemon(false);
    let before = tables(&state);
    let routes = [
        ("list", json!({})),
        ("show", json!({"name": "forge"})),
        ("add", add_body("forge")),
        ("edit", json!({"name": "forge", "value_b64": b64(VALUE)})),
        ("rotate", json!({"name": "forge", "value_b64": b64(VALUE)})),
        ("remove", json!({"name": "forge"})),
        ("forget", json!({"name": "forge", "now": true})),
    ];
    for (path, body) in routes {
        let (status, answer) = person(&state, path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(answer["error"], NOT_AVAILABLE, "{path}");
    }
    let (status, _) = call(&state, "GET", "status", None, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    start(&state);
    assert_eq!(
        state.connection_store_opened(),
        0,
        "the store was never constructed"
    );
    assert!(state.connection_notes().store.get().is_none());
    assert!(state.connection_store().is_err());
    assert_eq!(state.connection_store_opened(), 0);
    assert_eq!(tables(&state), before, "no table was created");
    assert!(!before.iter().any(|t| t == "connections"));
    // The meta route does not list the switch.
    let res = crate::http::router(state.clone())
        .oneshot(
            axum::http::Request::get("/v2/meta")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let meta: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        !meta["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == CONNECTIONS_FEATURE)
    );
}

#[tokio::test]
async fn a_test_build_uses_the_memory_store() {
    const _: () = assert!(
        vapor_os::secrets::TEST_BUILD,
        "vapord's tests are built with test-store"
    );
    let state = daemon(true);
    let (status, answer) = call(&state, "GET", "status", None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["backend"], "memory");
    assert_eq!(answer["test_build"], true);
    assert_eq!(state.connection_store_opened(), 1);
    store_of(&state);
    assert_eq!(state.connection_store_opened(), 1, "opened once");
}

#[tokio::test]
async fn only_the_person_on_this_host_reads_or_changes_connections() {
    let state = daemon(true);
    let (_, session) = state.tokens().issue("s1", "r1").unwrap().unwrap();
    let (wrapper, _) = state.tokens().issue("s1", "r1").unwrap().unwrap();
    for token in [session.as_str(), wrapper.as_str()] {
        for (path, body) in [("add", add_body("forge")), ("list", json!({}))] {
            let (status, answer) = call(&state, "POST", path, Some(token), body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            assert!(
                answer["error"]
                    .as_str()
                    .unwrap()
                    .contains("not from inside a session")
            );
        }
    }
    let (status, _) = call(&state, "POST", "add", None, add_body("forge")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(the_person_here(Some(&Writer::Person), HostRule::Relay).is_err());
    assert!(the_person_here(Some(&Writer::Person), HostRule::Remote).is_err());
    assert!(the_person_here(Some(&Writer::Person), HostRule::Socket).is_ok());
    assert!(the_person_here(Some(&Writer::Person), HostRule::Loopback(1)).is_ok());
    let relay = crate::http::relay_router(state.clone());
    let (status, _) = crate::relay::execute_rpc(
        &relay,
        "POST",
        "/v2/connections/add",
        Some(add_body("forge")),
    )
    .await;
    assert_eq!(status, 403);
    assert!(
        store_of(&state).keys().unwrap().is_empty(),
        "nothing was added"
    );
}

#[tokio::test]
async fn add_list_show_edit_rotate_remove_and_forget() {
    let state = daemon(true);
    let (status, added) = person(&state, "add", add_body("forge")).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let id = added["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("cn_"));
    assert_eq!(added["hosts"], json!(["api.example.com"]));
    assert_eq!(added["via"], json!(["request"]));
    assert_eq!(added["port"], 443);
    let fingerprint = added["fingerprint"].as_str().unwrap().to_owned();
    assert_eq!(fingerprint.len(), 8);

    let (status, again) = person(&state, "add", add_body("forge")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    let mut short = add_body("other");
    short["value_b64"] = json!(b64("short"));
    let (status, refused) = person(&state, "add", short).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(refused["error"].as_str().unwrap().contains("12 bytes"));
    let mut wildcard = add_body("other");
    wildcard["hosts"] = json!(["*.example.com"]);
    assert_eq!(
        person(&state, "add", wildcard).await.0,
        StatusCode::BAD_REQUEST
    );

    let (status, listed) = person(&state, "list", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["connections"][0]["name"], "forge");
    assert_eq!(
        listed["connections"][0]["fingerprint"],
        fingerprint.as_str()
    );
    assert_eq!(listed["repaired"], json!([]));

    // Changing where the value may go needs the value.
    let (status, refused) = person(
        &state,
        "edit",
        json!({"name": "forge", "hosts": ["evil.example.net"], "value_b64": b64(NEW_VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, edited) = person(
        &state,
        "edit",
        json!({"name": "forge", "hosts": ["api.example.com", "uploads.example.com"], "value_b64": b64(VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["id"], id.as_str());
    assert_eq!(edited["fingerprint"], fingerprint.as_str());
    assert_eq!(
        edited["hosts"],
        json!(["api.example.com", "uploads.example.com"])
    );
    let (status, _) = person(
        &state,
        "edit",
        json!({"name": "forge", "kind": "basic", "value_b64": b64(VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, rotated) = person(
        &state,
        "rotate",
        json!({"name": "forge", "value_b64": b64(NEW_VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["id"], id.as_str(), "rotation keeps the id");
    assert_ne!(rotated["fingerprint"], fingerprint.as_str());
    assert!(rotated["rotated_at"].is_u64());
    let (_, shown) = person(&state, "show", json!({"name": "forge"})).await;
    assert_eq!(shown["retired_values"], 1);
    // The old value no longer opens an edit; the new one does.
    let edit_old = json!({"name": "forge", "about": "x", "value_b64": b64(VALUE)});
    assert_eq!(
        person(&state, "edit", edit_old).await.0,
        StatusCode::FORBIDDEN
    );

    let (status, _) = person(&state, "forget", json!({"name": "forge", "now": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "forget waits for the remove");
    let (status, removed) = person(&state, "remove", json!({"name": "forge"})).await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    let store = store_of(&state);
    let keys = store.keys().unwrap();
    assert!(keys.iter().all(|k| k.starts_with("rt_")), "{keys:?}");
    assert_eq!(keys.len(), 2, "both values are retired");
    let (_, listed) = person(&state, "list", json!({})).await;
    assert_eq!(listed["connections"], json!([]));
    assert_eq!(listed["retired_values"], 2);

    // A connection added again under the same name gets a new id.
    let (_, readded) = person(&state, "add", add_body("forge")).await;
    assert_ne!(readded["id"], id.as_str());
    person(&state, "remove", json!({"name": "forge"})).await;

    let (status, _) = person(&state, "forget", json!({"name": "forge"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "forget needs --now");
    let (status, forgot) = person(&state, "forget", json!({"name": "forge", "now": true})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(forgot["retired_values_dropped"], 3);
    assert!(store.keys().unwrap().is_empty());
}

#[tokio::test]
async fn a_tampered_display_copy_is_detected_and_repaired_from_the_item() {
    let state = daemon(true);
    let (_, added) = person(&state, "add", add_body("forge")).await;
    let id = added["id"].as_str().unwrap().to_owned();
    let db = state.vapor_store().unwrap();
    let mut rows = db.connection_rows().unwrap();
    rows[0].hosts = vec!["evil.example.net".into()];
    rows[0].sensitive = true;
    let mut stray = rows[0].clone();
    stray.id = "cn_stray".into();
    stray.name = "stray".into();
    rows.push(stray);
    db.connection_rows_replace(&rows).unwrap();

    let (_, listed) = person(&state, "list", json!({})).await;
    assert_eq!(listed["repaired"], json!(["forge", "stray"]));
    assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["connections"][0]["hosts"],
        json!(["api.example.com"])
    );
    assert_eq!(listed["connections"][0]["sensitive"], false);
    // The item, not the copy, is what a later use reads.
    let item = store_of(&state).get(&id).unwrap().unwrap();
    let conn = Connection::from_item(&item).unwrap();
    assert_eq!(conn.settings.hosts, ["api.example.com"]);
    let (_, listed) = person(&state, "list", json!({})).await;
    assert_eq!(listed["repaired"], json!([]));

    // A deleted copy is rebuilt at start, without a list.
    let none: Vec<vapor_store::connections::ConnectionRow> = Vec::new();
    db.connection_rows_replace(&none).unwrap();
    let loaded = load(&*store_of(&state), &db, now_secs()).unwrap();
    assert_eq!(loaded.repaired, ["forge"]);
}

#[tokio::test]
async fn bodies_that_could_echo_a_value_are_refused_generically() {
    let state = daemon(true);
    // An escape in the value would make the parser build an unescaped copy, and its
    // error would quote the text.
    let raw = format!(
        "{{\"name\":\"forge\",\"kind\":\"bearer\",\"hosts\":[\"api.example.com\"],\"value_b64\":\"{}\\u0041\"}}",
        VALUE
    );
    let req = axum::http::Request::post("/v2/connections/add")
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .body(Body::from(raw))
        .unwrap();
    let res = crate::http::router(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("vcanary"));
    let mut unknown = add_body("forge");
    unknown["value"] = json!(VALUE);
    assert_eq!(
        person(&state, "add", unknown).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(store_of(&state).keys().unwrap().is_empty());
}

#[tokio::test]
async fn retired_values_go_after_their_keep_time() {
    let state = daemon(true);
    person(&state, "add", add_body("forge")).await;
    person(&state, "remove", json!({"name": "forge"})).await;
    let store = store_of(&state);
    let db = state.vapor_store().unwrap();
    assert_eq!(load(&*store, &db, now_secs()).unwrap().retired.len(), 1);
    let later = now_secs() + RETIRED_KEEP_SECS + 1;
    assert!(load(&*store, &db, later).unwrap().retired.is_empty());
    assert!(store.keys().unwrap().is_empty());
}

#[test]
fn the_switch_reads_its_variable() {
    assert!(!ConnectionNotes::new(false).on.load(Ordering::Relaxed));
    assert!(ConnectionNotes::new(true).on.load(Ordering::Relaxed));
    assert_eq!(CONNECTIONS_ENV, "VAPOR_CONNECTIONS");
}

/// With `vapor.db` on disk: after every change, no byte of the database, its journal,
/// or any other file the daemon wrote holds the value or its base64.
#[tokio::test]
async fn no_value_reaches_a_file_the_daemon_writes() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        RoutingPolicy::default(),
        Some(dir.path().join("state.json")),
        None,
    );
    state.set_local_token("t".into());
    state.set_connections(true);
    person(&state, "add", add_body("forge")).await;
    person(
        &state,
        "rotate",
        json!({"name": "forge", "value_b64": b64(NEW_VALUE)}),
    )
    .await;
    person(
        &state,
        "edit",
        json!({"name": "forge", "about": "x", "value_b64": b64(NEW_VALUE)}),
    )
    .await;
    person(&state, "list", json!({})).await;
    let db = state.vapor_store().unwrap();
    assert_eq!(db.connection_rows().unwrap().len(), 1);
    drop(db);
    let mut files = 0;
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() {
            continue;
        }
        files += 1;
        let bytes = std::fs::read(&path).unwrap();
        for secret in [
            VALUE.to_owned(),
            NEW_VALUE.to_owned(),
            b64(VALUE),
            b64(NEW_VALUE),
        ] {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{} holds a value",
                path.display()
            );
        }
    }
    assert!(files >= 1, "the database is on disk");
}
