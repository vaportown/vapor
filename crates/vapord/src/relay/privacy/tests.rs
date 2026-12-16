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
    let tasks = VIEW.tasks(vec![task.clone()]);
    let snapshot = VIEW.pool(pool.clone());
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
        assert_eq!(kind.project(VIEW, source).unwrap(), expected);
        assert!(!expected.to_string().contains("private-marker"));
    }
    assert_eq!(
        VIEW.event(PoolEvent::TaskUpdated(task)),
        Some(PoolEvent::TaskUpdated(tasks[0].clone()))
    );
    assert_eq!(
        VIEW.event(PoolEvent::Snapshot(pool)),
        Some(PoolEvent::Snapshot(snapshot))
    );
    for (name, raw) in v1()["pool_events"].as_object().unwrap() {
        let event: PoolEvent = serde_json::from_value(raw.clone()).unwrap();
        let projected = VIEW.event(event);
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
    assert!(VIEW.account(foreign).is_none());
}

#[test]
fn wrapper_lease_hostnames_stay_local_without_losing_active_leases() {
    let (_, mut pool) = changing_private_text("");
    let expected = pool.leases[0].clone();
    for host in [VIEW.host, "local", "private-laptop.invalid"] {
        pool.leases[0].host_id = HostId(host.into());
        assert_eq!(
            VIEW.lease(pool.leases[0].clone(), "private-laptop.invalid"),
            Some(expected.clone())
        );
    }
    pool.leases[0].host_id = HostId(crate::state::local_hostname());
    assert_eq!(
        VIEW.pool(pool.clone()).leases,
        std::slice::from_ref(&expected)
    );
    assert_eq!(
        VIEW.event(PoolEvent::LeaseAcquired(pool.leases[0].clone())),
        Some(PoolEvent::LeaseAcquired(expected))
    );
}

// A wrapper on another computer can lease from this daemon. Its session
// runs there, so the lease must never appear under this host's ID.
#[test]
fn a_lease_that_names_another_host_is_never_published_as_this_hosts() {
    let (_, mut pool) = changing_private_text("");
    for host in ["another-host", "private work station", ""] {
        pool.leases[0].host_id = HostId(host.into());
        assert_eq!(
            VIEW.lease(pool.leases[0].clone(), "private-laptop.invalid"),
            None
        );
        assert!(VIEW.pool(pool.clone()).leases.is_empty());
        assert!(
            VIEW.event(PoolEvent::LeaseAcquired(pool.leases[0].clone()))
                .is_none()
        );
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
