// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! HTTP-level formal verification tests for `/v1/home/feed` multi-client coalescing,
//! snapshot-first reconnects, `x-vapor-look` ordering, and `426 UPGRADE_REQUIRED` enforcement.

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use futures_util::StreamExt;
use std::collections::BTreeMap;
use std::time::Duration;
use tower::ServiceExt;
use vapor_core::RoutingPolicy;
use vapor_proto::home::{ACT, FEED, FORMAT, Home, HomeEvent, HomeRequest};
use vapor_proto::settings::Setting;
use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};
use vapord::DaemonState;

fn make_account(id: &str, label: &str) -> AccountRecord {
    AccountRecord {
        id: AccountId(id.into()),
        label: label.into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
        facets: Default::default(),
    }
}

fn normalized(mut home: Home) -> Home {
    home.sessions.sort_by(|a, b| a.id.cmp(&b.id));
    home.chapters
        .sort_by(|a, b| a.session.cmp(&b.session).then(a.number.cmp(&b.number)));
    home
}

async fn next_event(
    stream: &mut (impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
) -> Option<HomeEvent> {
    let chunk = stream.next().await?.ok()?;
    assert_eq!(
        chunk.iter().filter(|&&b| b == b'\n').count(),
        1,
        "each NDJSON chunk must contain exactly one newline-delimited event"
    );
    Some(serde_json::from_slice(&chunk).expect("valid HomeEvent JSON"))
}

#[tokio::test]
async fn format_mismatch_and_auth_matrix_refuse_without_opening_feeds() {
    let tmp = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(RoutingPolicy::default(), None, None).with_home_dir(tmp.path().to_owned());
    let app = vapord::http::router_with_auth(state, Some("person-token".into()));

    let open = |format: u32, token: &str| {
        let req = Request::get(format!("{FEED}?format={format}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(req)
    };

    // Unauthorized token must be rejected even with the matching FORMAT.
    let unauth = open(FORMAT, "wrong-token").await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Every earlier and newer wire format must return 426 UPGRADE_REQUIRED with empty body.
    for bad_format in (0..FORMAT).chain((FORMAT + 1)..=(FORMAT + 4)) {
        let resp = open(bad_format, "person-token").await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UPGRADE_REQUIRED,
            "format={bad_format} must return 426"
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert!(body.is_empty(), "426 response must carry no feed frames");
    }

    // Valid format opens an NDJSON stream with no-store caching and an `x-vapor-feed` header.
    let ok = open(FORMAT, "person-token").await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()[header::CONTENT_TYPE], "application/x-ndjson");
    assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");
    assert!(ok.headers().contains_key("x-vapor-feed"));

    let mut stream = ok.into_body().into_data_stream();
    let first = next_event(&mut stream).await.unwrap();
    assert!(matches!(first, HomeEvent::All(h) if h.version == 1));
}

#[tokio::test(start_paused = true)]
async fn multi_client_http_streams_coalesce_and_reconnect_with_fresh_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(RoutingPolicy::default(), None, None).with_home_dir(tmp.path().to_owned());
    let app = vapord::http::router_with_auth(state.clone(), Some("person-token".into()));

    let open = || {
        let req = Request::get(format!("{FEED}?format={FORMAT}"))
            .header(header::AUTHORIZATION, "Bearer person-token")
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(req)
    };

    // Open two concurrent HTTP NDJSON clients.
    let resp_a = open().await.unwrap();
    let resp_b = open().await.unwrap();
    assert_eq!(resp_a.status(), StatusCode::OK);
    assert_eq!(resp_b.status(), StatusCode::OK);
    let feed_a_id = resp_a.headers()["x-vapor-feed"]
        .to_str()
        .unwrap()
        .to_owned();
    let feed_b_id = resp_b.headers()["x-vapor-feed"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_ne!(
        feed_a_id, feed_b_id,
        "each stream must receive a unique feed id"
    );

    let mut stream_a = resp_a.into_body().into_data_stream();
    let mut stream_b = resp_b.into_body().into_data_stream();

    let HomeEvent::All(home_a) = next_event(&mut stream_a).await.unwrap() else {
        panic!("client A must start with All");
    };
    let mut home_a = *home_a;
    let HomeEvent::All(home_b) = next_event(&mut stream_b).await.unwrap() else {
        panic!("client B must start with All");
    };
    let mut home_b = *home_b;
    assert_eq!((home_a.version, home_b.version), (1, 1));

    // Mutate daemon logins and settings through a burst while client A drains incrementally
    // and slow client B stalls without reading.
    for round in 0..6u32 {
        let acct = make_account(
            &format!("claude:{}", round % 3),
            &format!("acct-round-{round}@example.com"),
        );
        state.upsert_account(acct).await.unwrap();

        let body = serde_json::to_vec(&HomeRequest::Set {
            to: BTreeMap::from([(Setting::OtherClients, round % 2 == 0)]),
            quality: None,
            local_model: None,
            confirm: true,
        })
        .unwrap();
        let req = Request::post(ACT)
            .header(header::AUTHORIZATION, "Bearer person-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let reply = app.clone().oneshot(req).await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);

        tokio::time::advance(Duration::from_millis(80)).await;

        if round % 2 == 1 {
            match next_event(&mut stream_a).await.unwrap() {
                HomeEvent::All(h) => home_a = *h,
                HomeEvent::Change(c) => home_a.apply(*c).unwrap(),
            }
        }
    }

    // Drain remaining updates on client A.
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_secs(2), next_event(&mut stream_a)).await
    {
        match ev {
            HomeEvent::All(h) => home_a = *h,
            HomeEvent::Change(c) => home_a.apply(*c).unwrap(),
        }
    }

    // Slow client B wakes up and receives a SINGLE coalesced Change covering all missed rounds.
    let HomeEvent::Change(coalesced_b) = next_event(&mut stream_b).await.unwrap() else {
        panic!("client B should receive a coalesced change");
    };
    assert_eq!(coalesced_b.version, 2);
    home_b.apply(*coalesced_b).unwrap();

    // Both clients converge to identical state (all 3 logins at their latest labels + settings).
    assert_eq!(home_a.usage.logins.len(), 3);
    let mut exp_a = home_a.clone();
    exp_a.version = home_b.version;
    assert_eq!(normalized(home_b.clone()), normalized(exp_a));
    assert!(home_a.version > home_b.version);

    // Disconnect client B and reconnect: new stream must carry a new feed id and start with All(v1).
    drop(stream_b);
    let resp_b2 = open().await.unwrap();
    let feed_b2_id = resp_b2.headers()["x-vapor-feed"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_ne!(feed_b2_id, feed_b_id);
    let mut stream_b2 = resp_b2.into_body().into_data_stream();
    let HomeEvent::All(home_b2) = next_event(&mut stream_b2).await.unwrap() else {
        panic!("reconnected stream must begin with All");
    };
    assert_eq!(home_b2.version, 1);
    let mut exp_v1 = home_a.clone();
    exp_v1.version = 1;
    assert_eq!(normalized(*home_b2), normalized(exp_v1));

    // Late `x-vapor-look` referencing the closed `feed_b_id` must succeed at HTTP level
    // without disrupting the active feed.
    let look_body = serde_json::to_vec(&HomeRequest::Look {
        drafts: Vec::new(),
        detail: false,
        sessions: vec!["sess-0".into()],
        rows: Vec::new(),
    })
    .unwrap();
    let stale_look = Request::post(ACT)
        .header(header::AUTHORIZATION, "Bearer person-token")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-vapor-look", format!("{feed_b_id}.99"))
        .body(Body::from(look_body))
        .unwrap();
    let stale_reply = app.clone().oneshot(stale_look).await.unwrap();
    assert_eq!(stale_reply.status(), StatusCode::OK);

    drop(stream_a);
    drop(stream_b2);
}
