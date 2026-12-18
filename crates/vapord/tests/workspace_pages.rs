// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Actual HTTP router, subprocess compiler, signed install and paired RPC allowlist.
use serde_json::{Value, json};
use vapor_core::RoutingPolicy;
use vapor_proto::PluginPermissions;
use vapor_store::{SignedPackage, generate_ed25519_keypair, sign_plugin_bundle};
use vapord::DaemonState;

mod support;
use support::rerun_in_installed_layout;

#[test]
fn overlapping_runs_share_the_layout_until_the_last_user_finishes() {
    use std::sync::{Arc, Mutex, Weak};

    // A private slot exercises the lifetime without copying any executables.
    let slot = Mutex::new(Weak::new());
    let create = || support::TempDir::new("workspace-layout");
    let first = support::shared_layout(&slot, create);
    let path = first.to_path_buf();
    let second = support::shared_layout(&slot, || panic!("rebuilt a live layout"));
    assert!(Arc::ptr_eq(&first, &second));
    drop(first);
    assert!(path.is_dir());
    drop(second);
    assert!(!path.exists());
    let next = support::shared_layout(&slot, create);
    assert_ne!(next.to_path_buf(), path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approved_plugin_page_is_discoverable_over_host_rpc_and_renders_on_demand() {
    if rerun_in_installed_layout(
        "approved_plugin_page_is_discoverable_over_host_rpc_and_renders_on_demand",
    ) {
        return;
    }
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let db = state.vapor_store().unwrap();
    let app = vapord::http::router(state);
    let page = "/v1/ui/pages/schedule";
    let (key, public) = generate_ed25519_keypair().unwrap();
    let id = "example/planner";
    let source = r#"export default definePlugin({
        id:"example/planner",
        pages:{
            schedule:{title:"Schedule",render(ctx){return {kind:"badge_pill",label:Object.keys(ctx).sort().join(",")+":"+ctx.page_id,accent_hex:"00bb77"};}},
            broken:{title:"Broken",render(){return {kind:"unknown_node"};}}
        },
        slots:{"session.row.leading_visual":{mode:"replace",render(task){
            if (task.id === "invalid") return {kind:"unknown_node"};
            return {kind:"badge_pill",label:task.id,accent_hex:"00bb77"};
        }}}
    });"#;
    let install = |granted: bool, version: &str| {
        let permissions = PluginPermissions {
            ui_slots: if granted {
                vec![
                    "workspace.pages".into(),
                    "session.row.leading_visual".into(),
                ]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let signature =
            sign_plugin_bundle(&key, id, version, source.as_bytes(), &permissions).unwrap();
        let raw = serde_json::to_vec(&SignedPackage {
            id: id.into(),
            version: version.into(),
            source: source.into(),
            signature,
            permissions,
        })
        .unwrap();
        db.install_signed_package(&raw, &public, true, 100).unwrap();
    };
    install(false, "1.0.0");
    let (status, catalog) = vapord::relay::execute_rpc(&app, "GET", "/v1/ui/pages", None).await;
    assert_eq!(status, 200, "{catalog}");
    assert!(
        !catalog
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "schedule")
    );
    assert_eq!(
        vapord::relay::execute_rpc(&app, "GET", page, None).await.0,
        404
    );
    for id in ["one", "invalid", "two"] {
        db.upsert_task(&serde_json::from_value(json!({
            "id":id, "prompt":"", "title":id, "provider":"claude", "cwd":"", "project":"",
            "rex_session":"", "state":"idle", "headline":"", "created_at_secs":1, "updated_at_secs":1
        })).unwrap()).unwrap();
    }
    let (status, prior) = vapord::relay::execute_rpc(
        &app,
        "POST",
        "/v1/ui/session-visuals",
        Some(json!(["invalid"])),
    )
    .await;
    assert_eq!(status, 200, "{prior}");
    assert_eq!(prior["invalid"]["child"], json!({"kind":"default_slot"}));
    // Keep the same router and record IDs while the icon, requested slots
    // and installed permissions change.
    let visual = "session.row.leading_visual";
    let batch = json!({"ids":["two","missing","one","one"],"slots":[visual,"composer.chips"]});
    let endpoint = "/v1/ui/session-slots";
    let read = || vapord::relay::execute_rpc(&app, "POST", endpoint, Some(batch.clone()));
    let (status, initial) = read().await;
    assert_eq!(status, 200, "{initial}");
    assert_eq!(initial.as_object().unwrap().len(), 3);
    assert_eq!(initial["one"][visual]["kind"], "icon_tile");
    assert_eq!(initial[""], json!({}));
    assert_eq!(read().await.1, initial);
    let (before, revision) = db.get_task_with_revision("one").unwrap().unwrap();
    let art = json!({"fallback_glyph":"test","accent_hex":"#af3301"});
    db.merge_task_facets("one", &[("session-art".into(), art)].into(), 1)
        .unwrap();
    let (after, revised) = db.get_task_with_revision("one").unwrap().unwrap();
    assert_eq!(before.updated_at_secs, after.updated_at_secs);
    assert_ne!(revision, revised);
    let (_, revised) = read().await;
    assert_eq!(revised["one"][visual]["fallback_glyph"], "test");
    assert_eq!(revised["two"], initial["two"]);
    let narrow = json!({"ids":["one","two"], "slots":[visual]});
    let (status, icons) = vapord::relay::execute_rpc(&app, "POST", endpoint, Some(narrow)).await;
    assert_eq!(status, 200, "{icons}");
    assert_eq!(icons, json!({"one":revised["one"],"two":revised["two"]}));
    assert_eq!(read().await.1, revised);
    assert_eq!(
        vapord::relay::execute_rpc(
            &app,
            "POST",
            "/v1/ui/session-slots?host_id=wrong",
            Some(batch.clone())
        )
        .await
        .0,
        404
    );
    install(true, "1.1.0");
    let (status, active) = read().await;
    assert_eq!(status, 200, "{active}");
    assert_eq!(active["one"][visual]["kind"], "badge_pill");
    assert_eq!(active["two"][visual]["label"], "two");
    assert_eq!(read().await.1, active);
    let (_, catalog) = vapord::relay::execute_rpc(&app, "GET", "/v1/ui/pages", None).await;
    assert!(
        catalog
            .as_array()
            .unwrap()
            .contains(&json!({"id":"schedule","title":"Schedule","plugin_id":"example/planner"}))
    );
    assert_eq!(
        vapord::relay::execute_rpc(&app, "GET", &format!("{page}?plugin_id=other"), None)
            .await
            .0,
        409
    );
    let pinned = format!("{page}?plugin_id=example%2Fplanner");
    let (status, node) = vapord::relay::execute_rpc(&app, "GET", &pinned, None).await;
    assert_eq!(status, 200, "{node}");
    assert_eq!(
        node,
        json!({"kind":"badge_pill", "label":"page_id:schedule", "accent_hex":"00bb77"})
    );
    let (status, _) = vapord::relay::execute_rpc(
        &app,
        "GET",
        "/v1/ui/pages/broken?plugin_id=example%2Fplanner",
        None,
    )
    .await;
    assert_eq!(status, 500);
    let (status, nodes) = vapord::relay::execute_rpc(
        &app,
        "POST",
        "/v1/ui/session-visuals",
        Some(json!(["two", "missing", "invalid", "one"])),
    )
    .await;
    assert_eq!(status, 200, "{nodes}");
    assert_eq!(
        nodes,
        json!({
            "two":{"kind":"badge_pill", "label":"two", "accent_hex":"00bb77"},
            "invalid":prior["invalid"],
            "one":{"kind":"badge_pill", "label":"one", "accent_hex":"00bb77"}
        })
    );
    assert_ne!(
        vapord::relay::execute_rpc(&app, "POST", page, Some(Value::Null))
            .await
            .0,
        200
    );
    assert_eq!(
        vapord::relay::execute_rpc(&app, "GET", "/v1/ui/pages?host_id=wrong", None)
            .await
            .0,
        404
    );
    install(false, "1.2.0");
    assert_eq!(read().await.1, revised);
    db.remove_task("one", 4).unwrap();
    assert_eq!(read().await.1, json!({"two":revised["two"],"":{}}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_pinned_and_locally_granted_forum_owner_receives_the_snapshot() {
    if rerun_in_installed_layout(
        "only_the_pinned_and_locally_granted_forum_owner_receives_the_snapshot",
    ) {
        return;
    }
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let db = state.vapor_store().unwrap();
    db.forum_post(
        "synthetic",
        None,
        "fixture",
        "fixture",
        "host-only fixture",
        1,
    )
    .unwrap();
    let app = vapord::http::router(state);
    let (key, publisher) = generate_ed25519_keypair().unwrap();
    let id = format!("local/{publisher}-forum");
    let source = format!(
        r##"export default definePlugin({{id:"{id}",pages:{{forum:{{title:"Personal forum",render(s){{return {{kind:"badge_pill",label:s.posts?s.posts[0].body:"minimal",accent_hex:"#ffffff"}}}}}}}}}})"##
    );
    let grant = |read: bool, version: &str| {
        let permissions = PluginPermissions {
            ui_slots: vec!["workspace.pages".into()],
            facets_read: if read {
                vec!["@vapor/forum".into()]
            } else {
                vec![]
            },
            ..Default::default()
        };
        let bytes = serde_json::to_vec(&SignedPackage {
            id: id.clone(),
            version: version.into(),
            source: source.clone(),
            signature: sign_plugin_bundle(&key, &id, version, source.as_bytes(), &permissions)
                .unwrap(),
            permissions,
        })
        .unwrap();
        db.install_signed_package(&bytes, &publisher, true, 1)
            .unwrap();
    };
    let pinned = format!("/v1/ui/pages/forum?plugin_id=local%2F{publisher}-forum");
    grant(false, "1");
    assert_eq!(
        vapord::relay::execute_rpc(&app, "GET", &pinned, None)
            .await
            .0,
        409
    );
    grant(true, "2");
    let (status, node) = vapord::relay::execute_rpc(&app, "GET", &pinned, None).await;
    assert_eq!(status, 200, "{node}");
    assert_eq!(node["label"], "host-only fixture");
    let (_, unscoped) = vapord::relay::execute_rpc(&app, "GET", "/v1/ui/pages/forum", None).await;
    assert_eq!(unscoped["label"], "minimal");
}

// spec[verify forum.view.documents]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forum_pages_walk_an_oversize_post_and_bind_the_cursor_to_one_thread() {
    if rerun_in_installed_layout(
        "forum_pages_walk_an_oversize_post_and_bind_the_cursor_to_one_thread",
    ) {
        return;
    }
    use vapord::relay::execute_rpc;
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let db = state.vapor_store().unwrap();
    let body = "🍃\n\"\\\u{1f}".repeat(12_000);
    let (thread, first) = db.forum_post("one", None, "Report", "A", &body, 1).unwrap();
    let (_, last) = db
        .forum_post("one", Some(&thread.id), "", "B", "Finish", 1)
        .unwrap();
    let (_, other) = db
        .forum_post("one", None, "Elsewhere", "C", "Private", 1)
        .unwrap();
    let app = vapord::http::router(state);
    let path = format!("/v1/forum?project=one&thread={}", thread.id);
    let (status, page) = execute_rpc(&app, "GET", &path, None).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["kind"], "thread_view");
    assert!(page.get("start").is_none());
    assert!(serde_json::to_vec(&page).unwrap().len() <= 128 * 1024);
    let prefix = page["posts"][0]["body"].as_str().unwrap();
    assert!(!prefix.is_empty());
    assert_eq!(
        page["next"],
        json!({"post":first.id, "offset":prefix.len()})
    );
    let anchored = format!("{path}&post={}", first.id);
    let (status, tail) = execute_rpc(
        &app,
        "GET",
        &format!("{anchored}&offset={}", prefix.len()),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(tail["start"], page["next"]);
    assert!(tail.get("next").is_none());
    assert_eq!(tail["posts"][0]["id"], first.id);
    assert_eq!(
        format!("{prefix}{}", tail["posts"][0]["body"].as_str().unwrap()),
        first.body
    );
    assert_eq!(tail["posts"][1]["id"], last.id);
    assert_eq!(tail["posts"][1]["body"], "Finish");
    assert!(serde_json::to_vec(&tail).unwrap().len() <= 128 * 1024);
    let (_, direct) = execute_rpc(&app, "GET", &format!("{path}&post={}", last.id), None).await;
    assert_eq!(direct["start"], json!({"post":last.id, "offset":0}));
    assert_eq!(direct["posts"].as_array().unwrap().len(), 1);
    for (query, code) in [
        (format!("{path}&post={}", other.id), 404),
        (format!("{anchored}&host_id=elsewhere"), 404),
        (anchored.replace("project=one", "project=two"), 404),
        (format!("{anchored}&offset=1"), 400),
        (format!("{anchored}&offset={}", first.body.len()), 400),
        (format!("{anchored}&offset=18446744073709551615"), 400),
        (format!("{path}&offset=1"), 400),
        (format!("/v1/forum?post={}", first.id), 400),
    ] {
        assert_eq!(
            execute_rpc(&app, "GET", &query, None).await.0,
            code,
            "{query}"
        );
    }
}
