// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::relay::{HostRefresh, handle_incoming_text, serialize_remote_message};
use axum::routing::get;
use proptest::prelude::*;
use std::time::Duration;
use tokio::time::Instant;
use vapor_proto::{AttentionKind, HostId};

const VIEW: Access<'_> = Access {
    host: "macbook-pro",
    leases: None,
    content: false,
};

fn v1() -> &'static Value {
    static FIXTURE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../vapor-proto/fixtures/v1.json")).unwrap()
    })
}

fn changing_private_text(text: &str) -> (TaskRecord, PoolSnapshot) {
    let mut task: TaskRecord = serde_json::from_value(v1()["task_record"].clone()).unwrap();
    for value in [
        &mut task.prompt,
        &mut task.cwd,
        &mut task.title,
        &mut task.project,
        &mut task.headline,
        &mut task.rex_session,
    ] {
        *value = text.into();
    }
    task.rex_window = Some(text.into());
    task.rex_block = Some(text.into());
    task.model = Some(text.into());
    task.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        since_secs: 11,
        message: text.into(),
    });
    for ns in [text, "vapor.resume", "vapor.landing", "session-art"] {
        task.facets
            .insert(ns.into(), json!({"value": [text], "detail": text}));
    }
    let mut pool: PoolSnapshot = serde_json::from_value(v1()["pool_snapshot"].clone()).unwrap();
    pool.metadata.insert(text.into(), text.into());
    for account in &mut pool.accounts {
        account.label = text.into();
        account.config_dir = Some(text.into());
        account.facets.insert(text.into(), json!([text]));
        match &mut account.readiness {
            AccountReadiness::Held { reason } | AccountReadiness::Limited { reason, .. } => {
                *reason = text.into()
            }
            _ => {}
        }
        if let Some(usage) = &mut account.usage {
            for group in &mut usage.groups {
                group.name = text.to_owned();
                group.models = vec![text.into()];
            }
        }
    }
    (task, pool)
}

// spec[verify ui.relay.typed]
#[test]
fn discovery_events_and_command_replies_share_the_same_projection() {
    let (task, pool) = changing_private_text("private-marker");
    let leases = local(&pool);
    let view = Access {
        leases: Some(&leases),
        ..VIEW
    };
    let tasks = view.tasks(vec![task.clone()]);
    let snapshot = view.pool(pool.clone());
    assert_eq!(tasks.len(), 1);
    assert_eq!(snapshot.accounts.len(), 4);
    assert_eq!(snapshot.leases.len(), 1);
    for (kind, source, expected) in [
        (Reply::Pool, json!(pool), json!(snapshot)),
        (Reply::Tasks, json!([task]), json!(tasks)),
        (
            Reply::Account,
            json!(pool.accounts[0]),
            json!(snapshot.accounts[0]),
        ),
    ] {
        assert_eq!(kind.project(view, source).unwrap(), expected);
        assert!(!expected.to_string().contains("private-marker"));
    }
    assert_eq!(
        view.event(PoolEvent::TaskUpdated(task)),
        Some(PoolEvent::TaskUpdated(tasks[0].clone()))
    );
    assert_eq!(
        view.event(PoolEvent::Snapshot(pool)),
        Some(PoolEvent::Snapshot(snapshot))
    );
    for (name, raw) in v1()["pool_events"].as_object().unwrap() {
        let event: PoolEvent = serde_json::from_value(raw.clone()).unwrap();
        let projected = view.event(event);
        let private = matches!(
            name.as_str(),
            "session_status"
                | "session_title"
                | "session_started"
                | "session_ended"
                | "approval_updated"
        );
        assert_eq!(projected.is_none(), private, "{name}");
        if let Some(projected) = projected {
            let wire = serialize_remote_message(&projected).unwrap();
            let decoded: PoolEvent = serde_json::from_str(&wire).unwrap();
            assert_eq!(decoded, projected);
            for private in [
                "@example.com",
                "held by operator",
                "rate limit reached",
                "https://",
                "fix-ci-lint",
                "/Users/",
                "fix ci lint",
            ] {
                assert!(!wire.contains(private), "{name} retained {private}");
            }
        }
    }
}

#[test]
fn invalid_routing_ids_are_never_rewritten_to_colliding_keys() {
    let (mut task, pool) = changing_private_text("private");
    for id in [
        "task-1700000000-12345678901234567890",
        "task-1700000000-12345678901234567890-resume-1",
        "claude:work",
        "session-1",
    ] {
        assert!(routing_id(id), "{id}");
    }
    for id in [
        "",
        ".",
        "..",
        "a/b",
        "api@example.invalid",
        "/tmp/key",
        "bad\r\nfield",
        "vpt_example000000",
        &"x".repeat(257),
    ] {
        assert!(!routing_id(id), "{id}");
        task.id = id.into();
        assert!(VIEW.event(PoolEvent::TaskUpdated(task.clone())).is_none());
        assert!(
            VIEW.event(PoolEvent::TaskRemoved { task_id: id.into() })
                .is_none()
        );
    }
    let mut foreign = pool.accounts[0].clone();
    foreign.host_id = Some(HostId("another-host".into()));
    assert!(VIEW.account(foreign, "private-laptop.invalid").is_none());
}

// An enrollment from before the installation ID names this computer by its
// hostname. `local_enrollment` treats it as local, so discovery must too.
#[test]
fn a_harness_enrolled_under_the_local_hostname_is_published_under_the_host_id() {
    const HOSTNAME: &str = "private-laptop.invalid";
    let (_, pool) = changing_private_text("");
    let mut expected = VIEW.account(pool.accounts[0].clone(), HOSTNAME).unwrap();
    expected.host_id = Some(HostId(VIEW.host.into()));
    for (host, pin, published_pin) in [
        (Some(HOSTNAME), None, None),
        (Some(VIEW.host), Some(HOSTNAME), Some(VIEW.host)),
        (None, Some("local"), Some(VIEW.host)),
        (Some(HOSTNAME), Some(VIEW.host), Some(VIEW.host)),
        // A pin to another computer is not this host's to publish.
        (Some(HOSTNAME), Some("another-host"), None),
    ] {
        let mut row = pool.accounts[0].clone();
        row.host_id = host.map(|id| HostId(id.into()));
        row.pinned_host = pin.map(|id| HostId(id.into()));
        assert!(
            vapor_providers::host_identity::local_enrollment(
                &row,
                Some(&HostId(VIEW.host.into())),
                HOSTNAME
            ) || pin == Some("another-host")
        );
        let mut want = expected.clone();
        want.host_id = host.map(|_| HostId(VIEW.host.into()));
        want.pinned_host = published_pin.map(|id| HostId(id.into()));
        let published = VIEW.account(row, HOSTNAME);
        assert_eq!(published, Some(want), "{host:?} {pin:?}");
        let wire = serialize_remote_message(&published).unwrap();
        assert!(!wire.contains("private-laptop"), "{wire}");
        assert!(!wire.contains("\"local\""), "{wire}");
    }
    // Discovery, events, and the command reply read the daemon's hostname.
    let hostname = crate::state::local_hostname();
    let mut legacy = pool.clone();
    legacy.accounts[0].host_id = Some(HostId(hostname.clone()));
    legacy.accounts[0].pinned_host = Some(HostId(hostname));
    let snapshot = VIEW.pool(legacy.clone());
    assert_eq!(snapshot.accounts.len(), pool.accounts.len());
    for field in [
        &snapshot.accounts[0].host_id,
        &snapshot.accounts[0].pinned_host,
    ] {
        assert_eq!(field.as_ref().map(|id| id.0.as_str()), Some(VIEW.host));
    }
    assert_eq!(
        VIEW.event(PoolEvent::AccountUpdated(legacy.accounts[0].clone())),
        Some(PoolEvent::AccountUpdated(snapshot.accounts[0].clone()))
    );
    assert_eq!(
        Reply::Account.project(VIEW, json!(legacy.accounts[0])),
        Some(json!(snapshot.accounts[0]))
    );
}

#[test]
fn a_session_recorded_under_the_local_hostname_is_published_under_the_host_id() {
    const HOSTNAME: &str = "private-laptop.invalid";
    let (mut task, _) = changing_private_text("");
    task.host_id = Some(HostId(VIEW.host.into()));
    let expected = VIEW.task(task.clone(), HOSTNAME).unwrap();
    task.host_id = Some(HostId(HOSTNAME.into()));
    let published = VIEW.task(task.clone(), HOSTNAME);
    assert_eq!(published, Some(expected.clone()));
    assert!(
        !serialize_remote_message(&published)
            .unwrap()
            .contains("private-laptop")
    );
    task.host_id = Some(HostId("another-host".into()));
    assert_eq!(VIEW.task(task.clone(), HOSTNAME), None);
    task.host_id = Some(HostId(crate::state::local_hostname()));
    assert_eq!(
        VIEW.tasks(vec![task.clone()]),
        std::slice::from_ref(&expected)
    );
    assert_eq!(
        VIEW.event(PoolEvent::TaskUpdated(task)),
        Some(PoolEvent::TaskUpdated(expected))
    );
}

#[tokio::test]
async fn the_listener_decides_which_leases_belong_here_even_after_restart() {
    use crate::http::{relay_router, router};
    use crate::relay::opening_access;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;
    let dir = tempfile::tempdir().unwrap();
    let cfg = RelayConfig {
        host_id: VIEW.host.into(),
        host_name: "studio".into(),
        relay_url: "https://relay.invalid".into(),
        token: "fixture".into(),
    };
    let start = || {
        DaemonState::load_for_host(
            Default::default(),
            Some(dir.path().join("pool.json")),
            None,
            HostId(cfg.host_id.clone()),
        )
        .unwrap()
    };
    let state = start();
    let (_, pool) = changing_private_text("");
    state
        .upsert_account(pool.accounts[0].clone())
        .await
        .unwrap();
    // Both wrappers supply the same name. Only one uses a local listener.
    let acquire =
        async |route: axum::Router, session: &str| {
            let request = Request::post("/v1/leases/acquire")
            .header("content-type", "application/json")
            .body(Body::from(json!({
                "session_id":session,"host_id":"local","provider":"claude","tier":"frontier",
                "exclude_accounts":[],"allow_model_fallback":false,"allow_cross_provider":false,
                "has_queued_images":false,"ttl_secs":300
            }).to_string())).unwrap();
            let res = route.oneshot(request).await.unwrap();
            assert_eq!(res.status(), 200);
            serde_json::from_slice::<Lease>(&to_bytes(res.into_body(), 1 << 16).await.unwrap())
                .unwrap()
        };
    let away = acquire(relay_router(state.clone()), "other").await;
    let here = acquire(router(state.clone()), "here").await;
    let check = async |state: &DaemonState| {
        let (view, _) = opening_access(&cfg, state).await;
        let all = state.snapshot().await;
        assert_eq!(all.leases.len(), 2);
        let projected = view.pool(all.clone());
        assert_eq!(projected.leases.len(), 1);
        assert_eq!(projected.leases[0].session_id, here.session_id);
        assert_eq!(projected.leases[0].host_id.0, cfg.host_id);
        assert!(view.event(PoolEvent::LeaseAcquired(away.clone())).is_none());
        assert!(view.event(PoolEvent::LeaseAcquired(here.clone())).is_some());
        let reply = Reply::Pool
            .project(view, serde_json::to_value(all).unwrap())
            .unwrap();
        assert_eq!(reply["leases"], json!(projected.leases));
    };
    check(&state).await;
    drop(state);
    check(&start()).await;
}

fn local(pool: &PoolSnapshot) -> crate::state::LocalLeases {
    let leases = crate::state::LocalLeases::default();
    let mut saved = pool.clone();
    saved.metadata.insert(
        "local_lease_tokens".into(),
        json!([VIEW.host, [pool.leases[0].token]]).to_string(),
    );
    leases.restore(&saved, &HostId(VIEW.host.into()));
    leases
}

#[test]
fn only_a_local_receipt_can_publish_a_lease_and_its_hostname_stays_here() {
    let (_, mut pool) = changing_private_text("");
    let expected = pool.leases[0].clone();
    for wrapper in [
        VIEW.host,
        "local",
        "private-laptop",
        "private-laptop.local",
        "PRIVATE-LAPTOP.",
        "private-laptop.corp.example.com",
        "another-host",
        "private work station",
        "192.168.1.5",
    ] {
        pool.leases[0].host_id = HostId(wrapper.into());
        let event = PoolEvent::LeaseAcquired(pool.leases[0].clone());
        assert!(VIEW.pool(pool.clone()).leases.is_empty());
        assert!(VIEW.event(event.clone()).is_none());
        let leases = local(&pool);
        let view = Access {
            leases: Some(&leases),
            ..VIEW
        };
        assert_eq!(
            view.pool(pool.clone()).leases,
            std::slice::from_ref(&expected)
        );
        assert_eq!(
            view.event(event),
            Some(PoolEvent::LeaseAcquired(expected.clone()))
        );
        let mut changed = pool.leases[0].clone();
        changed.session_id.0 = "another-session".into();
        assert!(view.event(PoolEvent::LeaseAcquired(changed)).is_none());
    }
}

// A token prefix inside a word is part of the name. A harness ID is a slug
// of its sign-in, such as "desk-jones".
#[test]
fn a_token_prefix_inside_a_word_keeps_the_routing_id() {
    for id in [
        "claude:desk-jones-example-com",
        "claude:task-runner-example-com",
        "codex:ask-anything-team",
        "risk-assessment-2026",
        "task-0123456789abcdef",
    ] {
        assert!(routing_id(id), "{id}");
    }
    for id in [
        "sk-ant-0123456789abcdef",
        "claude:sk-ant-0123456789abcdef",
        "host.sk-0123456789abcdef",
        "vpt_example000000",
    ] {
        assert!(!routing_id(id), "{id}");
    }
    let (redacted, hits) = scrub_text_secrets("sk-ant-0123456789abcdef");
    assert_eq!(hits, 1);
    assert!(!routing_id(&redacted[..1]));
}

#[tokio::test]
async fn status_only_does_not_launch_plugin_or_content_handlers() {
    for (method, path) in [
        ("POST", "/v2/dispatch"),
        ("GET", "/v1/history/tasks?q=private"),
        ("GET", "/v1/forum/snapshot?project=docs"),
        ("GET", "/v1/registry"),
        ("GET", "/v1/ui/pages"),
        ("POST", "/v1/ui/session-slots"),
        ("POST", "/v1/tasks/id/archive"),
        ("GET", "/v1/projects"),
        ("POST", "/v1/missions/commands"),
        ("POST", "/v1/routing/preview"),
        ("GET", "/v1/snapshot/../history/tasks"),
        ("GET", "/v1/snapshot%3f/private"),
        ("DELETE", "/v1/accounts/.."),
        ("DELETE", "/v1/accounts/other%2Fpath"),
        ("DELETE", "/v1/accounts/encoded%253Akey"),
        ("POST", "/v1/accounts/unsafe#suffix/hold"),
        ("POST", "/v1/accounts/a%00b/hold"),
        ("POST", "/v1/accounts/vpt_example000000/hold"),
    ] {
        let request = json!({"type": "rpc_request", "method":method, "path":path, "request_id":"read",
            "relay_content":true, "body":{"relay_content":true}});
        let wire = handle_incoming_text(&Router::new(), &request.to_string(), VIEW)
            .await
            .unwrap();
        let reply: Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(reply["status"], 403, "{path}");
        assert!(
            reply["body"]["error"]
                .as_str()
                .unwrap()
                .contains("--relay-content")
        );
    }
}

#[test]
fn valid_account_routes_preserve_literal_and_url_encoded_namespaces() {
    for id in [
        "claude:work",
        "claude%3Awork",
        "claude%3awork",
        "codex-a_b.c",
    ] {
        assert!(matches!(
            Reply::for_request("POST", &format!("/v1/accounts/{id}/hold?host_id=mac")),
            Some(Reply::Account)
        ));
        assert!(matches!(
            Reply::for_request("DELETE", &format!("/v1/accounts/{id}")),
            Some(Reply::Removed)
        ));
    }
}

#[test]
fn malformed_capabilities_never_become_successful_discovery() {
    let malformed = json!({"host":VIEW.host,"features":[{"name":42}]});
    assert!(Reply::Features.project(VIEW, malformed).is_none());
    let meta = json!({"host":VIEW.host,"features":[{"name":"private","levels":[]}],
        "details":{"log":"/private/log"}});
    assert_eq!(
        Reply::Features.project(VIEW, meta),
        Some(json!({"host":VIEW.host,"version":VERSION,"features":[]}))
    );
}

#[tokio::test]
async fn invalid_success_and_fuel_keys_must_not_publish_untyped_values() {
    let router = Router::new()
        .route(
            "/v1/snapshot",
            get(|| async { (axum::http::StatusCode::CREATED, "private") }),
        )
        .route(
            "/v1/fuel-pools/demo",
            get(|| async {
                axum::Json(
                    json!({"id":"demo","host":VIEW.host, "revision":1, "daily_microfuel":10,
                "weights":{"/private/path":1}}),
                )
            }),
        );
    for path in ["/v1/snapshot", "/v1/fuel-pools/demo"] {
        let request = json!({"type":"rpc_request","request_id":"wire","method":"GET","path":path});
        let wire = handle_incoming_text(&router, &request.to_string(), VIEW)
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&wire).unwrap()["status"], 502);
        assert!(!wire.contains("private"));
    }
}

// The fuel pool routes answer a stale revision with 409 and the host's own
// sentence. The remote client needs the conflict, and none of that text.
#[tokio::test]
async fn a_fuel_pool_conflict_keeps_its_status_and_none_of_the_host_text() {
    use axum::http::StatusCode;
    let refuse = |status: StatusCode| {
        move || async move {
            (
                status,
                axum::Json(json!({"error":"private /Users/dev/vapor.db revision 7",
                    "id":"private-pool","detail":["private"]})),
            )
        }
    };
    let router = Router::new()
        .route(
            "/v1/fuel-pools/commands",
            axum::routing::post(refuse(StatusCode::CONFLICT)),
        )
        .route("/v1/fuel-pools/stale", get(refuse(StatusCode::CONFLICT)))
        .route("/v1/fuel-pools/missing", get(refuse(StatusCode::NOT_FOUND)))
        .route("/v1/snapshot", get(refuse(StatusCode::CONFLICT)));
    for (method, path, status, conflict) in [
        ("POST", "/v1/fuel-pools/commands", 409, true),
        // A read changes nothing, so its conflict keeps the general sentence.
        ("GET", "/v1/fuel-pools/stale", 409, false),
        ("GET", "/v1/fuel-pools/missing", 404, false),
        ("GET", "/v1/snapshot", 409, false),
    ] {
        let request = json!({"type":"rpc_request","request_id":"wire","method":method,
            "path":path,"body":{"id":"demo","expected_revision":1}});
        let wire = handle_incoming_text(&router, &request.to_string(), VIEW)
            .await
            .unwrap();
        let reply: Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(reply["status"], status, "{path}");
        assert_eq!(
            reply["body"]["error"] == FUEL_POOL_CONFLICT,
            conflict,
            "{path}"
        );
        assert_eq!(reply["body"].as_object().unwrap().len(), 1, "{path}");
        assert!(!wire.contains("private"), "{path}");
        assert!(!wire.contains("revision"), "{path}");
    }
}

// Enumerate each decision in the refresh policy. The count occupies ten
// states. The other inputs are equality, the time boundary, invalidation,
// and whether a client can use an account's own freshness clock.
#[test]
fn every_refresh_transition_obeys_the_repair_and_freshness_guards() {
    let (_, pool) = changing_private_text("");
    let observed = &pool.accounts[0];
    let mut zero = observed.clone();
    zero.usage.as_mut().unwrap().observed_at_secs = 0;
    let mut unprobed = observed.clone();
    unprobed.usage = None;
    let accounts = [
        (&[][..], true),
        (std::slice::from_ref(observed), true),
        (std::slice::from_ref(&zero), false),
        (std::slice::from_ref(&unprobed), false),
    ];
    let sent = Instant::now();
    let ping = r#"{"type":"ping"}"#;
    for count in 0..=9 {
        for age in [0, 299, 300, 301] {
            for changed in [false, true] {
                for invalidate in [false, true] {
                    for (rows, can_skip) in accounts {
                        let mut guard = HostRefresh::default();
                        assert_eq!(guard.frame("old".into(), &[], sent), "old");
                        for _ in 0..count {
                            assert_eq!(guard.frame("old".into(), &[], sent), ping);
                        }
                        if invalidate {
                            guard.invalidate();
                        }
                        let payload = if changed { "new" } else { "old" };
                        let now = sent + Duration::from_secs(age);
                        let skip = can_skip && !invalidate && !changed && age < 300 && count < 9;
                        assert_eq!(
                            guard.frame(payload.into(), rows, now),
                            if skip { ping } else { payload }
                        );
                        if !can_skip {
                            // After falling back to the snapshot clock the
                            // first eligible frame must refresh the baseline.
                            assert_eq!(guard.frame(payload.into(), &[], now), payload);
                        }
                    }
                }
            }
        }
    }
}

proptest! {
    // Inputs that differ only in host-private text produce identical public values.
    // spec[verify naming.compat.relay-content]
    #[test]
    fn changing_only_private_columns_does_not_change_public_frames(
        text in prop::collection::vec(any::<char>(), 0..96)
    ) {
        let project = |(task, pool): (TaskRecord, PoolSnapshot)| {
            (VIEW.event(PoolEvent::TaskUpdated(task)), VIEW.event(PoolEvent::Snapshot(pool)))
        };
        let text = text.into_iter().collect::<String>();
        prop_assert_eq!(project(changing_private_text(&text)), project(changing_private_text("control")));
    }

    #[test]
    fn pings_require_the_last_published_snapshot_within_the_repair_window(
        trace in prop::collection::vec((
            prop_oneof![8 => 0u16..31, 1 => 0u16..500],
            0u8..24, 0u8..16
        ), 1..64)
    ) {
        let start = Instant::now();
        let mut elapsed = 0;
        let mut refresh = HostRefresh::default();
        let mut published = None;
        let mut skipped = 0;
        let mut version = 0;
        for (delay, invalidate, change) in trace {
            elapsed += u64::from(delay);
            if change == 0 {
                version = 1 - version;
            }
            if invalidate == 0 {
                refresh.invalidate();
                published = None;
            }
            let expected_ping = published.is_some_and(|(v,last)| version == v && elapsed < last + 300 && skipped < 9);
            let frame = refresh.frame(version.to_string(), &[], start + Duration::from_secs(elapsed));
            if expected_ping {
                prop_assert_eq!(frame, r#"{"type":"ping"}"#);
                skipped += 1;
            } else {
                prop_assert_eq!(frame, version.to_string());
                published = Some((version, elapsed));
                skipped = 0;
            }
        }
    }
}
