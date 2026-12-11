// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use axum::{
    Json, Router,
    extract::{WebSocketUpgrade, ws},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

fn fixture_profile() -> Vec<u8> {
    serde_json::to_vec(&json!({"version":1,"host_id":"fixture-host",
        "grant_id":format!("g-{}","1".repeat(32)), "credential":format!("vapor-view-{}","2".repeat(64))})).unwrap()
}

fn page(name: &str, sequence: u8, previous: Option<u8>) -> Value {
    json!({"kind":"snapshot","cursor":format!("c-{sequence:032x}"),
        "previous":previous.map(|p| format!("c-{p:032x}")), "offset":0,"total":1,"reset":false,
        "rows":[{"id":format!("r-{:032x}",1),"revision":format!("v-{:032x}",2),
        "name":name,"status":"working","project":null,"mode":"live"}]})
}

async fn serve(app: Router) -> (String, super::super::OwnedTask<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = super::super::OwnedTask(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    (endpoint, server)
}

async fn after_loading(reader: &SessionsViewReader) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame: Value = serde_json::from_str(&reader.next_message().await.unwrap()).unwrap();
            if frame["kind"] != "loading" {
                return frame;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn only_the_named_socket_opens_and_withdrawal_clears_the_page() {
    let (withdraw, mut withdrawn) = watch::channel(false);
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = Router::new()
        .route(
            "/v2/subscriptions",
            get(move |ws: WebSocketUpgrade, headers: HeaderMap| async move {
                assert_eq!(
                    headers["authorization"],
                    format!("Bearer vapor-view-{}", "2".repeat(64))
                );
                ws.on_upgrade(move |mut socket| async move {
                    let ws::Message::Text(first) = socket.recv().await.unwrap().unwrap() else {
                        panic!()
                    };
                    let command: SessionViewCommand = serde_json::from_str(&first).unwrap();
                    let SessionViewCommand::Subscribe {
                        subscription,
                        request,
                    } = command
                    else {
                        panic!()
                    };
                    assert!(request.valid());
                    assert_eq!(request.host_id, "fixture-host");
                    for result in [page("Example", 1, None), json!({"kind":"unavailable"})] {
                        if result["kind"] == "unavailable" {
                            withdrawn.changed().await.unwrap();
                        }
                        let frame = json!({"subscription":subscription,"result":result});
                        socket
                            .send(ws::Message::Text(frame.to_string().into()))
                            .await
                            .unwrap();
                    }
                })
            }),
        )
        .fallback(move || {
            requests.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::NOT_FOUND }
        });
    let (endpoint, _server) = serve(app).await;
    let reader = SessionsViewReader::open(endpoint, fixture_profile(), "reader".into()).unwrap();
    assert_eq!(after_loading(&reader).await["rows"][0]["name"], "Example");
    withdraw.send(true).unwrap();
    assert_eq!(after_loading(&reader).await, json!({"kind":"unavailable"}));
    assert_eq!(count.load(Ordering::SeqCst), 0);
    reader.stop();
    assert!(reader.next_message().await.is_none());
}

#[tokio::test]
async fn socket_404_uses_only_the_equally_scoped_read() {
    let count = Arc::new(AtomicUsize::new(0));
    let reads = count.clone();
    let app = Router::new()
        .route("/v2/subscriptions", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/v2/queries/read",
            post(move |Json(request): Json<SessionViewRequest>| {
                reads.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(request.valid());
                    Json(page("Saved", 1, None))
                }
            }),
        );
    let (endpoint, _server) = serve(app).await;
    let reader = SessionsViewReader::open(endpoint, fixture_profile(), "reader".into()).unwrap();
    assert_eq!(after_loading(&reader).await["rows"][0]["name"], "Saved");
    reader.stop();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn scope_predecessor_fields_and_row_bounds_are_checked_before_paint() {
    assert!(
        SessionsViewReader::open(
            "https://example.invalid".into(),
            fixture_profile(),
            "reader".into()
        )
        .is_err()
    );
    let value = page("A", 2, Some(1));
    let result: SessionViewResult = serde_json::from_value(value.clone()).unwrap();
    assert!(!accept(&result, 0, None, None));
    assert!(accept(&result, 0, None, Some(&format!("c-{:032x}", 1))));
    for (key, replacement) in [
        ("name", json!("line\nbreak")),
        ("id", json!("other")),
        ("revision", json!("old")),
    ] {
        let mut bad = value.clone();
        bad["rows"][0][key] = replacement;
        assert!(!accept(
            &serde_json::from_value(bad).unwrap(),
            0,
            None,
            Some(&format!("c-{:032x}", 1))
        ));
    }
    let mut bad = value;
    bad["rows"][0]["prompt"] = json!("fixture");
    assert!(serde_json::from_value::<SessionViewResult>(bad).is_err());
}

#[tokio::test]
async fn locating_a_moved_row_replaces_one_subscription_and_drops_its_retired_frame() {
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = Router::new().route(
        "/v2/subscriptions",
        get(move |upgrade: WebSocketUpgrade| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                upgrade.on_upgrade(|mut socket| async move {
                    let mut old = String::new();
                    for op in ["subscribe", "unsubscribe", "subscribe"] {
                        let ws::Message::Text(text) = socket.recv().await.unwrap().unwrap() else {
                            panic!()
                        };
                        let cmd: Value = serde_json::from_str(&text).unwrap();
                        assert_eq!(cmd["op"], op);
                        let id = cmd["subscription"].as_str().unwrap();
                        if op == "unsubscribe" {
                            assert_eq!(id, old);
                        } else if old.is_empty() {
                            old = id.to_owned();
                            let first = json!({"subscription":id,"result":page("Before", 1, None)});
                            socket
                                .send(ws::Message::Text(first.to_string().into()))
                                .await
                                .unwrap();
                        } else {
                            assert_ne!(id, old);
                            let target = &cmd["request"]["locate"];
                            assert_eq!(target["id"], format!("r-{:032x}", 1));
                            assert_eq!(target["revision"], format!("v-{:032x}", 2));
                            assert_eq!(cmd["request"]["offset"], 0);
                            assert!(cmd["request"]["cursor"].is_null());
                            let retired =
                                json!({"subscription":old,"result":{"kind":"unavailable"}});
                            socket
                                .send(ws::Message::Text(retired.to_string().into()))
                                .await
                                .unwrap();
                            let mut moved = page("Before", 3, None);
                            moved["offset"] = json!(50);
                            moved["total"] = json!(51);
                            socket
                                .send(ws::Message::Text(
                                    json!({"subscription":id,"result":moved}).to_string().into(),
                                ))
                                .await
                                .unwrap();
                        }
                    }
                    let _ = socket.recv().await;
                })
            }
        }),
    );
    let (endpoint, _server) = serve(app).await;
    let reader = SessionsViewReader::open(endpoint, fixture_profile(), "moved".into()).unwrap();
    let first = after_loading(&reader).await;
    let row = &first["rows"][0];
    assert!(reader.locate(
        row["id"].as_str().unwrap().into(),
        row["revision"].as_str().unwrap().into()
    ));
    let moved = after_loading(&reader).await;
    assert_eq!(moved["offset"], 50);
    assert_eq!(moved["rows"][0], *row);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    reader.stop();
}

#[test]
fn paired_locations_cannot_select_an_origin_or_carry_a_local_credential() {
    let locator = json!({"version":1,"audience":PAIRED_AUDIENCE,"issuer":PAIRED_ISSUER,
        "host_id":"synthetic","grant_id":format!("g-{:032x}",7)});
    let device = format!("vpt_{}", "1".repeat(64));
    for (key, wrong) in [
        ("issuer", "http://localhost"),
        ("audience", "wrong"),
        ("endpoint", PAIRED_ISSUER),
        ("credential", "local"),
    ] {
        let mut bad = locator.clone();
        bad[key] = json!(wrong);
        assert!(
            SessionsViewReader::open_paired(
                serde_json::to_vec(&bad).unwrap(),
                device.clone(),
                "fixture".into()
            )
            .is_err()
        );
    }
    assert!(
        SessionsViewReader::open_paired(
            serde_json::to_vec(&locator).unwrap(),
            format!("vapor-view-{}", "a".repeat(64)),
            "fixture".into()
        )
        .is_err()
    );
}

#[test]
fn a_slow_consumer_only_observes_the_current_authorized_page() {
    let (changed, mut consumer) = watch::channel(());
    let shared = Shared {
        current: Mutex::new(Current {
            request: PageRequest {
                generation: 1,
                offset: 0,
                cursor: None,
                locate: None,
            },
            display: Display::Loading,
            stopped: false,
        }),
        changed,
        navigate: watch::channel(()).0,
    };
    for seq in 1..=200 {
        let snapshot = serde_json::from_value(page("Example", seq, None)).unwrap();
        shared.show(1, Display::Page(Arc::new(snapshot)));
    }
    shared.show(1, Display::Unavailable);
    let retired = serde_json::from_value(page("Retired", 201, None)).unwrap();
    shared.show(0, Display::Page(Arc::new(retired)));
    assert!(consumer.has_changed().unwrap());
    consumer.borrow_and_update();
    assert_eq!(
        shared.current.lock().unwrap().display.json(),
        r#"{"kind":"unavailable"}"#
    );
    shared.show(1, Display::Unavailable);
    assert!(!consumer.has_changed().unwrap());
}

#[tokio::test]
async fn paired_fallback_uses_the_issuer_prefix_and_an_authenticated_named_read() {
    let missed = Arc::new(AtomicUsize::new(0));
    let broad = missed.clone();
    let app = Router::new()
        .route(
            "/api/relay/v2/subscriptions",
            get(|uri: axum::http::Uri| async move {
                assert_eq!(uri.query(), Some("host_id=phone%2Dfixture%26demo%2F1"));
                StatusCode::NOT_FOUND
            }),
        )
        .route(
            "/api/relay/v2/queries/read",
            post(
                |headers: HeaderMap, Json(request): Json<SessionViewRequest>| async move {
                    assert_eq!(
                        headers["authorization"],
                        format!("Bearer vpt_{}", "7".repeat(64))
                    );
                    assert!(request.valid());
                    assert_eq!(request.host_id, "phone-fixture&demo/1");
                    Json(page("Reviewed phone row", 1, None))
                },
            ),
        )
        .fallback(move || {
            broad.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::NOT_FOUND }
        });
    let (url, _server) = serve(app).await;
    let target =
        transport::Endpoint::new(&url, true, Some(format!("vpt_{}", "7".repeat(64)))).unwrap();
    let reader = SessionsViewReader::start(
        target,
        "phone-fixture".into(),
        "phone-fixture&demo/1".into(),
        format!("g-{:032x}", 1),
    )
    .unwrap();
    let view = after_loading(&reader).await;
    assert_eq!(view["rows"][0]["name"], "Reviewed phone row");
    assert_eq!(missed.load(Ordering::SeqCst), 0);
    reader.stop();
}

#[test]
fn subscribed_replacements_must_advance_the_cursor() {
    let result = serde_json::from_value(page("Changed", 9, Some(9))).unwrap();
    assert!(!accept(&result, 0, None, Some(&format!("c-{:032x}", 9))));
}

#[tokio::test]
async fn opening_the_same_named_panel_twice_has_distinct_subscription_ids() {
    let (send, mut ids) = tokio::sync::mpsc::channel(2);
    let app = Router::new().route(
        "/v2/subscriptions",
        get(move |upgrade: WebSocketUpgrade| {
            let send = send.clone();
            async move {
                upgrade.on_upgrade(move |mut socket| async move {
                    let ws::Message::Text(text) = socket.recv().await.unwrap().unwrap() else {
                        panic!()
                    };
                    let SessionViewCommand::Subscribe { subscription, .. } =
                        serde_json::from_str(&text).unwrap()
                    else {
                        panic!()
                    };
                    send.send(subscription).await.unwrap();
                    let _ = socket.recv().await;
                })
            }
        }),
    );
    let (endpoint, _server) = serve(app).await;
    let open = || {
        SessionsViewReader::open(endpoint.clone(), fixture_profile(), "sessions".into()).unwrap()
    };
    let (first, second) = (open(), open());
    let (one, two) = tokio::time::timeout(Duration::from_secs(5), async {
        (ids.recv().await.unwrap(), ids.recv().await.unwrap())
    })
    .await
    .unwrap();
    assert_ne!(one, two);
    first.stop();
    second.stop();
}
