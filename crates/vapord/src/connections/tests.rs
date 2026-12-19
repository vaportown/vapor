// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

mod initial_names;

use super::*;
use axum::body::Body;
use std::sync::OnceLock;
use tower::ServiceExt as _;
use vapor_core::RoutingPolicy;

const VALUE: &str = "vcanary_00112233445566778899aabbccddeeff00112233";
const NEW_VALUE: &str = "vcanary_ffeeddccbbaa99887766554433221100ffeeddcc";

fn b64(text: &str) -> String {
    SecretBytes::copy_of(text.as_bytes())
        .to_base64()
        .to_string()
}

struct TestDaemon {
    state: DaemonState,
    local: OnceLock<axum::Router>,
}

impl TestDaemon {
    fn new(state: DaemonState) -> Self {
        Self {
            state,
            local: OnceLock::new(),
        }
    }

    fn with_plugins(self, plugins: crate::plugins::PluginRegistry) -> Self {
        Self::new(self.state.with_plugins(plugins))
    }

    fn with_home_dir(self, home: std::path::PathBuf) -> Self {
        Self::new(self.state.with_home_dir(home))
    }

    fn with_rex_client(self, rex: Arc<dyn crate::rex_client::RexClient>) -> Self {
        Self::new(self.state.with_rex_client(rex))
    }

    fn router(&self) -> axum::Router {
        // Only the fixture owns the router. Handlers hold the daemon state alone.
        self.local
            .get_or_init(|| crate::http::router(self.state.clone()))
            .clone()
    }
}

impl std::ops::Deref for TestDaemon {
    type Target = DaemonState;
    fn deref(&self) -> &DaemonState {
        &self.state
    }
}

/// A daemon with its store in memory and its local token set in memory: no test here
/// reaches a file of a real install or a platform secret store.
fn daemon(on: bool) -> TestDaemon {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.set_local_token("t".into());
    state.set_connections(on);
    TestDaemon::new(state)
}

async fn call(
    state: &TestDaemon,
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
    let res = state
        .router()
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

async fn person(state: &TestDaemon, path: &str, body: Value) -> (StatusCode, Value) {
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

#[tokio::test]
async fn forum_quotes_recheck_the_whole_post_and_personal_metadata_after_registration() {
    use sha2::{Digest, Sha256};
    use vapor_store::forum_quotes::{QuoteSelection, QuoteSource, QuoteWrite};
    let state = daemon(true);
    assert_eq!(store_of(&state).backend().as_str(), "memory");
    let db = state.vapor_store().unwrap();
    let mut selections = Vec::new();
    // A protected value outside the selected range can straddle a 64 KiB boundary.
    for (i, body) in [
        format!("word {}{}", "x ".repeat(32763), VALUE),
        "word alone".into(),
        "word again".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let (thread, post) = db
            .forum_post("books", None, "Source", "reader", &body, 1)
            .unwrap();
        let source = QuoteSource {
            host_id: "desk".into(),
            project: "books".into(),
            thread_id: thread.id,
            post_id: post.id,
            body_sha256: format!("{:x}", Sha256::digest(&body)),
        };
        let rev = state
            .with_forum_quote_check(|check| db.prepare_forum_quote(&source, check))
            .unwrap()
            .unwrap();
        let selection: QuoteSelection = serde_json::from_value(json!({
            "host_id":"desk","project":"books","post_id":source.post_id,"thread_id":source.thread_id,"body_sha256":source.body_sha256,
            "source_revision":rev,"request_id":format!("{i:032x}"),"start_utf8":0,"end_utf8":4,
            "surface":{"view_id":"forum","instance_id":"shipped-field","component_id":"body","revision":1,
                       "field":{"kind":"session","id": if i == 2 { VALUE } else { "reading" }}},
            "comment":if i == 1 { VALUE } else { "note" }
        })).unwrap();
        assert_eq!(
            state
                .with_forum_quote_check(|check| db.save_forum_quote_checked(&selection, check))
                .unwrap(),
            QuoteWrite::Saved
        );
        selections.push((source, selection));
    }
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let page = state
        .with_forum_quote_check(|check| {
            db.forum_quotes_checked("desk", "books", "", None, None, check)
        })
        .unwrap()
        .unwrap();
    assert!(page.items.is_empty());
    for (i, (source, mut selection)) in selections.into_iter().enumerate() {
        if i == 0 {
            assert!(
                state
                    .with_forum_quote_check(|check| db.prepare_forum_quote(&source, check))
                    .unwrap()
                    .is_none()
            );
        }
        selection.request_id = format!("{:032x}", i + 20);
        assert_eq!(
            state
                .with_forum_quote_check(|check| db.save_forum_quote_checked(&selection, check))
                .unwrap(),
            QuoteWrite::Unavailable
        );
    }
}

#[tokio::test]
async fn a_local_redaction_batch_hides_a_registered_value_and_never_reads_the_real_store() {
    let state = daemon(true);
    let (added, _) = person(&state, "add", add_body("forge")).await;
    assert!(added.is_success());
    assert_eq!(store_of(&state).backend().as_str(), "memory");
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v2/redact")
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .body(Body::from(
            json!({"texts":[format!("before {VALUE} after"),"ordinary text"]}).to_string(),
        ))
        .unwrap();
    let response = state.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        reply,
        json!({"texts":["before [connection forge] after","ordinary text"]})
    );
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
    assert!(state.connection_notes().store.lock().unwrap().is_none());
    assert!(state.connection_store().is_err());
    assert_eq!(state.connection_store_opened(), 0);
    assert_eq!(tables(&state), before, "no table was created");
    assert!(!before.iter().any(|t| t == "connections"));
    // The meta route does not list the switch.
    let res = state
        .router()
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

#[test]
fn store_open_retries_after_contention_and_shares_the_success() {
    let state = daemon(true);
    let busy = state
        .connection_notes()
        .open_store(|| Err(std::io::ErrorKind::WouldBlock.into()));
    assert!(busy.is_err());
    std::thread::scope(|scope| {
        let mut callers = Vec::new();
        for _ in 0..4 {
            callers.push(scope.spawn(|| state.connection_store().unwrap()));
        }
        let stores: Vec<_> = callers.into_iter().map(|t| t.join().unwrap()).collect();
        for store in &stores[1..] {
            assert!(Arc::ptr_eq(&stores[0], store));
        }
    });
    assert_eq!(state.connection_store_opened(), 1);
}

#[tokio::test]
async fn the_local_router_lives_for_one_test_daemon() {
    let on = daemon(true);
    let off = daemon(false);
    let lifetime = Arc::downgrade(on.plugins());
    let (status, memory) = call(&on, "GET", "status", None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memory["backend"], "memory");
    assert!(
        on.local.get().is_some(),
        "first request did not retain its router"
    );
    assert!(off.local.get().is_none());
    assert_eq!(
        call(&off, "GET", "status", None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(off.connection_store_opened(), 0);
    drop(on);
    assert!(
        lifetime.upgrade().is_none(),
        "router retained the test daemon"
    );
}

// spec[verify connection.test.no-real-store]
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
        json!({"name": "forge", "value_b64": b64(NEW_VALUE), "current_b64": b64(VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(
        rotated["id"],
        id.as_str(),
        "rotation with the value keeps the id"
    );
    assert_eq!(rotated["id_kept"], true);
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
    let res = state.router().oneshot(req).await.unwrap();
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
    let state = TestDaemon::new(state);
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

/// A daemon whose store is `store`, as a restarted daemon finds it.
fn restarted(store: Arc<dyn SecretStore>) -> DaemonState {
    let state = daemon(true).state;
    *state.connection_notes().store.lock().unwrap() = Some(store);
    state
}

#[tokio::test]
async fn wrong_values_are_counted_and_checks_wait_even_after_a_restart() {
    let state = daemon(true);
    let (_, added) = person(&state, "add", add_body("forge")).await;
    let id = added["id"].as_str().unwrap().to_owned();
    let wrong = json!({"name": "forge", "about": "x", "value_b64": b64(NEW_VALUE)});
    let right = json!({"name": "forge", "about": "x", "value_b64": b64(VALUE)});
    // A right value clears the count.
    for _ in 0..4 {
        assert_eq!(
            person(&state, "edit", wrong.clone()).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        person(&state, "edit", right.clone()).await.0,
        StatusCode::OK
    );
    let store = store_of(&state);
    assert!(store.get(&Lockout::key(&id)).unwrap().is_none());
    for _ in 0..FREE_FAILURES {
        assert_eq!(
            person(&state, "edit", wrong.clone()).await.0,
            StatusCode::FORBIDDEN
        );
    }
    // Now even the right value waits, here and after a restart.
    let (status, answer) = person(&state, "edit", right.clone()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{answer}");
    assert!(
        answer["error"].as_str().unwrap().contains("1 minute"),
        "{answer}"
    );
    let again = TestDaemon::new(restarted(store.clone()));
    assert_eq!(
        person(&again, "edit", right.clone()).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A rotate with a current value is checked the same way.
    let rotate = json!({"name": "forge", "value_b64": b64(NEW_VALUE), "current_b64": b64(VALUE)});
    assert_eq!(
        person(&again, "rotate", rotate).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Once the wait has passed, the right value is accepted and the count cleared.
    let mut count = Lockout::from_item(&store.get(&Lockout::key(&id)).unwrap().unwrap()).unwrap();
    assert_eq!(count.failures, FREE_FAILURES);
    count.last_failure_at -= FIRST_WAIT_SECS + 1;
    store
        .put(&Lockout::key(&id), &count.to_item().unwrap())
        .unwrap();
    assert_eq!(person(&again, "edit", right).await.0, StatusCode::OK);
    assert!(store.get(&Lockout::key(&id)).unwrap().is_none());
    assert_eq!(wait_after(4), 0);
    assert_eq!(wait_after(5), 60);
    assert_eq!(wait_after(6), 120);
    assert_eq!(wait_after(40), MAX_WAIT_SECS);
}

/// Simulate a store stopping at a write boundary. A fresh daemon can open the
/// same protected items without inheriting this daemon's database or memory.
struct StopAfterWrites {
    inner: Arc<dyn SecretStore>,
    remaining: StdMutex<usize>,
}

impl StopAfterWrites {
    fn write(&self) -> std::io::Result<()> {
        let mut remaining = self.remaining.lock().unwrap();
        *remaining = remaining
            .checked_sub(1)
            .ok_or_else(|| std::io::Error::other("simulated interruption"))?;
        Ok(())
    }
}

impl SecretStore for StopAfterWrites {
    fn backend(&self) -> vapor_os::secrets::Backend {
        self.inner.backend()
    }
    fn keys(&self) -> std::io::Result<Vec<String>> {
        self.inner.keys()
    }
    fn get(&self, key: &str) -> std::io::Result<Option<SecretBytes>> {
        self.inner.get(key)
    }
    fn put(&self, key: &str, item: &SecretBytes) -> std::io::Result<()> {
        self.write()?;
        self.inner.put(key, item)
    }
    fn delete(&self, key: &str) -> std::io::Result<bool> {
        self.write()?;
        self.inner.delete(key)
    }
}

#[tokio::test]
async fn a_rotation_keeps_one_live_identity_across_every_store_interruption() {
    for allowed in 0..=6 {
        let setup = daemon(true);
        let (_, added) = person(&setup, "add", add_body("forge")).await;
        let old_id = added["id"].as_str().unwrap();
        let store = store_of(&setup);
        let count = Lockout {
            connection: old_id.to_owned(),
            failures: 2,
            last_failure_at: now_secs(),
        };
        let lock = Lockout::key(old_id);
        store.put(&lock, &count.to_item().unwrap()).unwrap();
        let interrupted = TestDaemon::new(restarted(Arc::new(StopAfterWrites {
            inner: store.clone(),
            remaining: allowed.into(),
        })));
        let _ = person(
            &interrupted,
            "rotate",
            json!({"name":"forge", "value_b64":b64(NEW_VALUE)}),
        )
        .await;

        // Lose the first restart during its replay as well.
        let partial = TestDaemon::new(restarted(Arc::new(StopAfterWrites {
            inner: store.clone(),
            remaining: 1.into(),
        })));
        let _ = person(&partial, "show", json!({"name":"forge"})).await;
        let mut first_id = None;
        for _ in 0..2 {
            let again = TestDaemon::new(restarted(store.clone()));
            let (status, shown) = person(&again, "show", json!({"name":"forge"})).await;
            assert_eq!(status, StatusCode::OK, "after {allowed} writes: {shown}");
            let id = shown["id"].as_str().unwrap();
            assert_eq!(first_id.get_or_insert_with(|| id.to_owned()), id);
            let live = Connection::from_item(&store.get(id).unwrap().unwrap()).unwrap();
            let keys = store.keys().unwrap();
            assert_eq!(
                keys.iter().filter(|k| k.starts_with(LIVE_PREFIX)).count(),
                1
            );
            if allowed == 0 {
                assert_eq!(id, old_id);
                assert!(keys.contains(&lock));
                assert!(live.value.same_as(&SecretBytes::copy_of(VALUE.as_bytes())));
            } else {
                assert_ne!(
                    id, old_id,
                    "durable rotation must finish after {allowed} writes"
                );
                assert!(
                    live.value
                        .same_as(&SecretBytes::copy_of(NEW_VALUE.as_bytes()))
                );
                assert!(!keys.iter().any(|k| k == old_id));
                assert!(!keys.contains(&lock));
                let retired: Vec<_> = keys
                    .iter()
                    .filter(|k| k.starts_with(RETIRED_PREFIX))
                    .collect();
                assert_eq!(retired.len(), 1);
                let old = Retired::from_item(&store.get(retired[0]).unwrap().unwrap()).unwrap();
                assert_eq!(old.connection, old_id);
                assert!(old.value.same_as(&SecretBytes::copy_of(VALUE.as_bytes())));
                assert_eq!(keys.len(), 2);
            }
        }
    }
}

#[tokio::test]
async fn a_rotate_without_the_current_value_gives_a_new_id() {
    let state = daemon(true);
    let (_, added) = person(&state, "add", add_body("forge")).await;
    let id = added["id"].as_str().unwrap().to_owned();
    let (status, rotated) = person(
        &state,
        "rotate",
        json!({"name": "forge", "value_b64": b64(NEW_VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["id_kept"], false);
    assert_eq!(rotated["replaced_id"], id.as_str());
    assert_ne!(rotated["id"], id.as_str());
    let store = store_of(&state);
    assert!(store.get(&id).unwrap().is_none(), "the old id is gone");
    let (_, shown) = person(&state, "show", json!({"name": "forge"})).await;
    assert_eq!(shown["id"], rotated["id"]);
    // A wrong current value is refused and counted.
    let new_id = rotated["id"].as_str().unwrap().to_owned();
    let (status, _) = person(
        &state,
        "rotate",
        json!({"name": "forge", "value_b64": b64(VALUE), "current_b64": b64(VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(store.get(&Lockout::key(&new_id)).unwrap().is_some());
    // Rotating to the same value with it typed again keeps the id and draws a new key.
    let before = Connection::from_item(&store.get(&new_id).unwrap().unwrap()).unwrap();
    let (status, same) = person(
        &state,
        "rotate",
        json!({"name": "forge", "value_b64": b64(NEW_VALUE), "current_b64": b64(NEW_VALUE)}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["id"], new_id.as_str());
    let after = Connection::from_item(&store.get(&new_id).unwrap().unwrap()).unwrap();
    assert_ne!(before.fp_key.expose(), after.fp_key.expose());
}

#[tokio::test]
async fn forget_reaches_a_live_connections_rotated_values_and_ids() {
    let state = daemon(true);
    person(&state, "add", add_body("forge")).await;
    for value in [NEW_VALUE, VALUE] {
        let current = if value == VALUE { NEW_VALUE } else { VALUE };
        let (status, _) = person(
            &state,
            "rotate",
            json!({"name": "forge", "value_b64": b64(value), "current_b64": b64(current)}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, forgot) = person(&state, "forget", json!({"name": "forge", "now": true})).await;
    assert_eq!(status, StatusCode::OK, "{forgot}");
    assert_eq!(forgot["retired_values_dropped"], 2);
    // A removed connection's values, while a newer one has the name, go by its id.
    let (_, shown) = person(&state, "show", json!({"name": "forge"})).await;
    let old_id = shown["id"].as_str().unwrap().to_owned();
    person(&state, "remove", json!({"name": "forge"})).await;
    person(&state, "add", add_body("forge")).await;
    let (_, forgot) = person(&state, "forget", json!({"name": "forge", "now": true})).await;
    assert_eq!(
        forgot["retired_values_dropped"], 0,
        "the newer one has none"
    );
    let (_, forgot) = person(&state, "forget", json!({"id": old_id, "now": true})).await;
    assert_eq!(forgot["retired_values_dropped"], 1);
    let keys = store_of(&state).keys().unwrap();
    assert!(keys.iter().all(|k| k.starts_with("cn_")), "{keys:?}");
}

#[tokio::test]
async fn planted_items_are_reported_by_id_and_removed_by_id() {
    let state = daemon(true);
    let (_, added) = person(&state, "add", add_body("forge")).await;
    let id = added["id"].as_str().unwrap().to_owned();
    let store = store_of(&state);
    // A second item with the same name and a smaller id, and one whose settings fail.
    let mut twin = Connection::from_item(&store.get(&id).unwrap().unwrap()).unwrap();
    twin.id = format!("cn_{}", "0".repeat(26));
    twin.settings.hosts = vec!["evil.example.net".into()];
    store.put(&twin.id, &twin.to_item().unwrap()).unwrap();
    let mut bad = Connection::from_item(&store.get(&id).unwrap().unwrap()).unwrap();
    bad.id = format!("cn_{}", "1".repeat(26));
    bad.name = "other".into();
    bad.settings.hosts = vec!["127.0.0.1".into()];
    store.put(&bad.id, &bad.to_item().unwrap()).unwrap();
    for (path, body) in [
        ("list", json!({})),
        ("show", json!({"name": "forge"})),
        (
            "edit",
            json!({"name": "forge", "about": "x", "value_b64": b64(VALUE)}),
        ),
    ] {
        let (status, answer) = person(&state, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {answer}");
        let error = answer["error"].as_str().unwrap();
        assert!(
            error.contains(&id) && error.contains(&twin.id) && error.contains(&bad.id),
            "{error}"
        );
    }
    for drop_id in [&twin.id, &bad.id] {
        let (status, answer) = person(&state, "remove", json!({"id": drop_id})).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }
    let (status, listed) = person(&state, "list", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["connections"][0]["id"], id.as_str());
    assert_eq!(
        listed["connections"][0]["hosts"],
        json!(["api.example.com"])
    );
}

#[tokio::test]
async fn retired_values_are_capped_per_connection() {
    let state = daemon(true);
    let (_, added) = person(&state, "add", add_body("forge")).await;
    let id = added["id"].as_str().unwrap().to_owned();
    let store = store_of(&state);
    let now = now_secs();
    for i in 0..RETIRED_PER_CONNECTION + 3 {
        let old = Retired {
            connection: id.clone(),
            name: "forge".into(),
            auth: Auth::Bearer,
            value: SecretBytes::copy_of(VALUE.as_bytes()),
            retired_at: now - 100 + i as u64,
        };
        let key = item::mint_id(RETIRED_PREFIX, now_ms()).unwrap();
        store.put(&key, &old.to_item().unwrap()).unwrap();
    }
    let db = state.vapor_store().unwrap();
    let loaded = load(&*store, &db, now).unwrap();
    assert_eq!(loaded.retired.len(), RETIRED_PER_CONNECTION);
    let oldest = loaded
        .retired
        .iter()
        .map(|(_, r)| r.retired_at)
        .min()
        .unwrap();
    assert_eq!(oldest, now - 100 + 3, "the newest are kept");
    assert_eq!(store.keys().unwrap().len(), 1 + RETIRED_PER_CONNECTION);
}

#[tokio::test]
async fn a_request_from_inside_a_running_session_is_refused() {
    let state = daemon(true);
    // This test process stands in for a running session's wrapper.
    state
        .adopt_session(vapor_proto::AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: vapor_proto::SessionId("wrapper-1".into()),
            account_id: vapor_proto::AccountId("claude:work".into()),
            provider: vapor_proto::ProviderKind::Claude,
            cwd: "/work".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    assert_eq!(wrapper_pids(&state), [std::process::id()]);
    let from = |peer: Peer| not_from_a_session(&state, Some(peer)).err().map(|r| r.0);
    assert_eq!(
        from(Peer::Process(std::process::id())),
        Some(StatusCode::FORBIDDEN)
    );
    assert_eq!(from(Peer::Unknown), Some(StatusCode::FORBIDDEN));
    assert_eq!(
        from(Peer::Process(1)),
        None,
        "launchd or init is no session's"
    );
    assert!(not_from_a_session(&state, None).is_ok());
    // Through the router, with the connection recorded as the server records it.
    let req = axum::http::Request::post("/v2/connections/add")
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .extension(axum::extract::ConnectInfo(
            Peer::Process(std::process::id()),
        ))
        .body(Body::from(add_body("forge").to_string()))
        .unwrap();
    let res = state.router().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(store_of(&state).keys().unwrap().is_empty());
    // Possession of the synthetic person credential cannot authorize a wrapped
    // process, or an unidentified peer while a wrapper is running.
    for peer in [Peer::Process(std::process::id()), Peer::Unknown] {
        let summaries = axum::http::Request::post("/v1/history/session-summaries")
            .header("content-type", "application/json")
            .header("authorization", "Bearer t")
            .extension(axum::extract::ConnectInfo(peer))
            .body(Body::from(
                json!({"host_id":state.host_id().0,"tasks":[{"task_id":"focus","session_id":"wrapper-1"}]}).to_string(),
            ))
            .unwrap();
        let result = state.router().oneshot(summaries).await.unwrap();
        assert_eq!(result.status(), StatusCode::FORBIDDEN);
    }
    let model_request = axum::http::Request::post("/v2/dispatch")
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .extension(axum::extract::ConnectInfo(
            Peer::Process(std::process::id()),
        ))
        .body(Body::from(
            json!({"prompt":"hello","route":{"choice":"auto","ultra":false}}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        state
            .router()
            .oneshot(model_request)
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let request = axum::http::Request::post("/v2/redact")
        .header("content-type", "application/json")
        .header("authorization", "Bearer t")
        .extension(axum::extract::ConnectInfo(
            Peer::Process(std::process::id()),
        ))
        .body(Body::from(json!({"texts":["ordinary"]}).to_string()))
        .unwrap();
    let res = state.router().oneshot(request).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "the person token retains its attribution check"
    );
}

#[tokio::test]
async fn the_env_delivery_is_not_offered() {
    let state = daemon(true);
    let mut body = add_body("forge");
    body["via"] = json!(["env"]);
    assert_eq!(person(&state, "add", body).await.0, StatusCode::BAD_REQUEST);
    let mut body = add_body("forge");
    body["exposed_env"] = json!("TOKEN");
    assert_eq!(person(&state, "add", body).await.0, StatusCode::BAD_REQUEST);
}

/// The body of an ordinary request shares the server's read buffer, so the wipe does
/// nothing to it; this pins that, so nothing relies on the wipe.
#[test]
fn the_wipe_leaves_a_shared_body_alone() {
    let whole = Bytes::from(b"{\"value_b64\":\"dmNhbmFyeQ==\"}".to_vec());
    let body = whole.slice(..);
    wipe(body);
    assert!(whole.starts_with(b"{\"value_b64\""));
    let alone = Bytes::from(b"abc".to_vec());
    wipe(alone);
}

async fn redact_batch(app: &axum::Router, texts: &[String], token: &str) -> (StatusCode, Value) {
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v2/redact")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(json!({"texts":texts}).to_string()))
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let code = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY)
        .await
        .unwrap();
    (code, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn registered_values_are_scrubbed_in_each_supported_text_representation() {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let state = daemon(true);
    let app = state.router();
    let raw = "fixture/År⛵️🌊?=/%\\\"!";
    let mut registration = add_body("forge");
    registration["value_b64"] = json!(b64(raw));
    registration["kind"] = json!("basic");
    registration["user"] = json!("sample");
    assert!(person(&state, "add", registration).await.0.is_success());
    let (wrapper, session) = state
        .tokens()
        .issue("synthetic-id", "fixture")
        .unwrap()
        .unwrap();
    let mut forms = vec![
        raw.to_owned(),
        raw.as_bytes().iter().map(|b| format!("{b:02x}")).collect(),
        raw.as_bytes().iter().map(|b| format!("{b:02X}")).collect(),
        raw.as_bytes().iter().map(|b| format!("%{b:02X}")).collect(),
        raw.encode_utf16().map(|b| format!("\\u{b:04X}")).collect(),
        serde_json::to_string(raw)
            .unwrap()
            .trim_start_matches('"')
            .strip_suffix('"')
            .unwrap()
            .into(),
    ];
    for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
        for prefix in ["", "x", "xy"] {
            let joined = format!("{prefix}{raw}tail");
            forms.push(engine.encode(joined.as_bytes()));
            let mime = engine.encode(format!("{}{raw}{}", "x".repeat(55), "y".repeat(80)));
            for width in [64, 76] {
                forms.push(
                    mime.as_bytes()
                        .chunks(width)
                        .map(|chunk| std::str::from_utf8(chunk).unwrap())
                        .collect::<Vec<_>>()
                        .join("\r\n"),
                );
            }
        }
    }
    forms.push(STANDARD.encode(format!("sample:{raw}")));
    let expected_len = forms.len();
    let (status, answer) = redact_batch(&app, &forms, &wrapper).await;
    assert_eq!(status, StatusCode::OK);
    let out = answer["texts"].as_array().unwrap();
    assert_eq!(out.len(), expected_len);
    for (i, text) in out.iter().enumerate() {
        assert!(
            text.as_str().unwrap().contains("[connection forge]"),
            "representation {i}"
        );
    }
    assert_eq!(out.last().unwrap(), "[connection forge]");
    assert_eq!(
        redact_batch(&app, &[raw.into()], &session).await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn redaction_reloads_after_changes_preserves_ordinary_text_and_limits_each_caller() {
    let state = daemon(true);
    let app = state.router();
    let texts = vec![
        VALUE.to_owned(),
        NEW_VALUE.to_owned(),
        "line 1\nline 2".into(),
    ];
    assert_eq!(
        redact_batch(&app, &texts, "t").await.1["texts"],
        json!(texts)
    );
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    assert_eq!(
        redact_batch(&app, &texts, "t").await.1["texts"],
        json!(["[connection forge]", NEW_VALUE, "line 1\nline 2"])
    );
    let rotated = person(
        &state,
        "rotate",
        json!({"name":"forge","value_b64":b64(NEW_VALUE)}),
    )
    .await;
    assert!(rotated.0.is_success());
    assert_eq!(
        redact_batch(&app, &texts, "t").await.1["texts"],
        json!(["[connection forge]", "[connection forge]", "line 1\nline 2"])
    );
    let (other, _) = state
        .tokens()
        .issue("other-wrapper", "fixture")
        .unwrap()
        .unwrap();
    let plain = vec!["short".into()];
    for _ in 0..57 {
        assert_eq!(redact_batch(&app, &plain, "t").await.0, StatusCode::OK);
    }
    assert_eq!(
        redact_batch(&app, &plain, "t").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(redact_batch(&app, &plain, &other).await.0, StatusCode::OK);
    let off = daemon(false);
    assert_eq!(
        redact_batch(&off.router(), &plain, "t").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(off.connection_store_opened(), 0);
}

#[tokio::test]
async fn redaction_refuses_remote_sources_and_invalid_batches_before_loading_values() {
    let state = daemon(true);
    let batch = json!({"texts":["ordinary text"]});
    for (rule, token, body, expected) in [
        (HostRule::Remote, "t", batch.clone(), StatusCode::FORBIDDEN),
        (HostRule::Relay, "t", batch.clone(), StatusCode::FORBIDDEN),
        (HostRule::Socket, "wrong", batch, StatusCode::UNAUTHORIZED),
        (
            HostRule::Socket,
            "t",
            json!({"texts":[]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            HostRule::Socket,
            "t",
            json!({"texts":vec!["x"; 65]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            HostRule::Socket,
            "t",
            json!({"text":"x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            HostRule::Socket,
            "t",
            json!({"texts":["x"],"session":"other"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            HostRule::Socket,
            "t",
            json!({"texts":["x".repeat(MAX_BODY)]}),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let router = crate::events_v2::routes(state.clone(), rule, None).with_state(state.clone());
        let response = router
            .oneshot(
                axum::http::Request::post("/redact")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    assert_eq!(state.connection_store_opened(), 0);
}

#[tokio::test]
async fn redaction_merges_shared_bytes_and_refuses_labels_containing_a_registered_value() {
    let state = daemon(true);
    let app = state.router();
    let add = |name, value: &str| {
        let mut body = add_body(name);
        body["value_b64"] = json!(b64(value));
        body
    };
    assert!(
        person(&state, "add", add("first", "fixture-one-two"))
            .await
            .0
            .is_success()
    );
    assert!(
        person(&state, "add", add("second", "one-two-three"))
            .await
            .0
            .is_success()
    );
    let (code, answer) =
        redact_batch(&app, &["before fixture-one-two-three after".into()], "t").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(answer["texts"], json!(["before [connection first] after"]));
    assert!(
        person(&state, "add", add("fixture-one-two", "another-fixture"))
            .await
            .0
            .is_success()
    );
    let (code, answer) = redact_batch(&app, &["another-fixture".into()], "t").await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!answer.to_string().contains("fixture"));
}

#[tokio::test]
async fn redaction_pauses_and_preserves_a_restored_item_with_an_unreadable_format_or_field() {
    for (field, replacement) in [
        ("format", json!(99)),
        ("name", json!("two lines\nhere")),
        ("connection", json!("cn_wrong")),
        ("auth", json!({"scheme":"basic","user":"with:colon"})),
        ("value_b64", json!(b64("short"))),
    ] {
        let state = daemon(true);
        let app = state.router();
        assert!(
            person(&state, "add", add_body("forge"))
                .await
                .0
                .is_success()
        );
        assert!(
            person(&state, "remove", json!({"name":"forge"}))
                .await
                .0
                .is_success()
        );
        let store = store_of(&state);
        let key = store
            .keys()
            .unwrap()
            .into_iter()
            .find(|k| k.starts_with(RETIRED_PREFIX))
            .unwrap();
        let original = store.get(&key).unwrap().unwrap();
        let mut restored: Value = serde_json::from_slice(original.expose()).unwrap();
        restored[field] = replacement;
        // Age alone cannot authorize deletion of a record in an unreadable format.
        restored["retired_at"] = json!(0);
        store
            .put(
                &key,
                &SecretBytes::copy_of(&serde_json::to_vec(&restored).unwrap()),
            )
            .unwrap();
        let (code, answer) = redact_batch(&app, &[VALUE.into()], "t").await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{field}");
        assert!(answer.get("texts").is_none());
        assert!(!answer.to_string().contains(VALUE));
        assert!(store.get(&key).unwrap().is_some(), "{field}");
    }
}

#[tokio::test(start_paused = true)]
async fn registered_values_stay_out_of_automatic_session_names() {
    let state = daemon(true).with_plugins(crate::plugins::PluginRegistry::default());
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let mut task: vapor_proto::TaskRecord = serde_json::from_value(json!({
        "id":"t-naming","session_id":"pane","prompt":"","title":"","provider":"codex",
        "cwd":format!("/fixture/{VALUE}"),"project":"synthetic","rex_session":"",
        "state":"working","headline":"","created_at_secs":1,"updated_at_secs":1,
        "origin":"terminal","facets":{"session-art":{"source":"fixture"}}
    }))
    .unwrap();
    // Exercise both checks as first names. A later signal on a named
    // session would correctly skip the namer altogether.
    let (first, rest) = VALUE.split_at(16);
    for (index, (title, expected)) in [
        (
            format!("Investigate {VALUE}"),
            "Investigate [connection forge]",
        ),
        (format!("{first}\u{7}{rest}"), "[connection forge]"),
    ]
    .into_iter()
    .enumerate()
    {
        task.id = format!("t-naming-{index}");
        task.session_id = Some(vapor_proto::SessionId(format!("pane-{index}")));
        state.hold_tasks().upsert(task.clone());
        state.emit_event(vapor_proto::PoolEvent::SessionTitle {
            session_id: task.session_id.clone().unwrap(),
            title,
        });
        naming_retry::until(|| state.get_task(&task.id).unwrap().title == expected).await;
    }
    assert_eq!(
        state.get_task(&task.id).unwrap().cwd,
        format!("/fixture/{VALUE}")
    );
}

mod naming_retry;
