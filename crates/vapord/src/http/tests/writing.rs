// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

// spec[verify library.capture.prompt-links+2] spec[verify library.capture.persons-writing-only]
#[tokio::test]
async fn automatic_links_need_confirmed_person_launch_and_continuous_consent() {
    use serde_json::json;
    use vapor_store::reading::Scope;
    let dir = tempfile::tempdir().unwrap();
    let (listing, _) = channel();
    let (_, answer) = channel();
    let (opened, _) = channel();
    let state = DaemonState::new(
        Default::default(),
        Some(dir.path().join("state.json")),
        None,
    )
    .with_home_dir(dir.path().to_owned())
    .with_rex_client(Arc::new(GatedRex {
        listing: Mutex::new(listing),
        answer: Mutex::new(answer),
        opened: Mutex::new(opened),
        block: Ok(Some("block:1")),
        list_error: None,
    }));
    state.skip_auto_name_for_test();
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let app = router_with_auth(state.clone(), Some("fixture".into()));
    let article = "https://example.org/article";
    let body = json!({"prompt":format!("{article} {article} `https://example.org/code`"),"host_id":host,"provider":"codex"});
    let prompt = "/v1/dispatch?prompt_author=person";
    let links = |v: &serde_json::Value| {
        let scope = Scope {
            host: host.clone(),
            kind: "session".into(),
            id: v["task"]["id"].as_str().unwrap().into(),
        };
        db.reading_list(&scope, &Default::default()).unwrap()
    };
    let start = |path, body: serde_json::Value| {
        let app = app.clone();
        async move {
            let (status, response) = send_dispatch(app, path, &body, "fixture").await;
            assert_eq!(status, 200, "{response}");
            response
        }
    };
    assert!(links(&start(prompt, body.clone()).await).is_empty());
    let epoch = db.set_reading_enabled(host, true).unwrap().unwrap();
    assert!(
        links(&start(prompt, body.clone()).await).is_empty(),
        "old consent covers replies only"
    );
    let (status, policy) = send_dispatch(
        app.clone(),
        "/v1/links/on",
        &json!({"host_id":host,"revision":epoch,"scope":"writing"}),
        "fixture",
    )
    .await;
    assert_eq!((status, policy["scope"].as_str()), (200, Some("writing")));
    for path in [
        "/v1/dispatch",
        "/v1/dispatch?prompt_author=other",
        "/v1/dispatch?prompt_author=person&prompt_author=other",
    ] {
        assert!(links(&start(path, body.clone()).await).is_empty());
    }
    let (status, unverified) = send_dispatch(router(state.clone()), prompt, &body, "bogus").await;
    assert_eq!(status, 200);
    assert!(
        links(&unverified).is_empty(),
        "a marker is not a credential"
    );
    let mut no_host = body.clone();
    no_host.as_object_mut().unwrap().remove("host_id");
    assert!(links(&start(prompt, no_host).await).is_empty());
    let (status, paired) = send_dispatch(relay_router(state.clone()), prompt, &body, "relay").await;
    assert_eq!(status, 200);
    assert_eq!(links(&paired).len(), 1);
    let personal = start(prompt, body.clone()).await;
    let saved = links(&personal);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].item.url, article);
    let mut routed = json!({"prompt":article,"host_id":host,"route":{"choice":"auto","ultra":false},
        "receipt":{"id":"0123456789abcdef0123456789abcdef","action":"start"}});
    let path = "/v2/dispatch?prompt_author=person";
    let first = start(path, routed.clone()).await;
    let saved = links(&first);
    assert_eq!(saved.len(), 1);
    let scope = Scope {
        host: host.clone(),
        kind: "session".into(),
        id: first["task"]["id"].as_str().unwrap().into(),
    };
    db.reading_forget(&scope, &saved[0].item.id, saved[0].item.revision)
        .unwrap();
    assert!(
        links(&start(path, routed.clone()).await).is_empty(),
        "a replay cannot re-save a forgotten URL"
    );
    routed["receipt"]["action"] = json!("check");
    assert!(links(&start(path, routed).await).is_empty());
    db.set_reading_enabled(host, false).unwrap();
    assert!(links(&start(prompt, body).await).is_empty());
}

// spec[verify library.capture.prompt-links+2] spec[verify library.capture.per-writing-limit]
#[tokio::test]
async fn notes_capture_only_the_first_explicit_personal_save() {
    use serde_json::json;
    use vapor_store::reading::Scope;
    let (_dir, state, _, id) = observe_legacy_dispatch(Ok(Some("block:1"))).await;
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let app = router_with_auth(state.clone(), Some("fixture".into()));
    let subject = json!({"host_id":host,"kind":"session","id":id});
    let scope = Scope {
        host: host.clone(),
        kind: "session".into(),
        id,
    };
    let save = |body: serde_json::Value| {
        let app = app.clone();
        async move { send_dispatch(app, "/v1/notes/save", &body, "fixture").await }
    };
    let note = json!({"subject":subject,"id":"11111111-2222-3333-4444-555555555555","title":"Notes","source":"terminal","body":"https://example.org/book"});
    let (status, original) = save(note.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(original["personal"], true);
    assert_eq!(original["transcript"], note["body"]);
    db.change_writing_policy(host, true, 0).unwrap();
    assert_eq!(save(note.clone()).await.1, original);
    let mut meeting = note.clone();
    meeting["id"] = json!("11111111-2222-3333-4444-555555555556");
    meeting["transcript"] = json!("https://example.org/meeting");
    assert_eq!(save(meeting.clone()).await.0, 400);
    meeting.as_object_mut().unwrap().remove("body");
    assert_eq!(save(meeting).await.0, 200);
    assert!(
        db.personal_readings(&scope, &Default::default())
            .unwrap()
            .is_empty()
    );
    let mut writing = note.clone();
    writing["id"] = json!("11111111-2222-3333-4444-555555555557");
    writing["body"] = json!(
        (0..6)
            .map(|n| format!("https://example.org/story-{n} "))
            .collect::<String>()
    );
    assert_eq!(save(writing.clone()).await.0, 200);
    let (_, options) = send_dispatch(
        app.clone(),
        "/v1/links/choices",
        &json!({"subject":subject}),
        "fixture",
    )
    .await;
    assert_eq!(options["private_urls"].as_array().unwrap().len(), 6);
    assert_eq!(options["urls"], json!([]));
    assert!(
        db.personal_readings(&scope, &Default::default())
            .unwrap()
            .is_empty()
    );
    writing["body"] = note["body"].clone();
    assert_eq!(save(writing.clone()).await.0, 409);
    writing["id"] = json!("11111111-2222-3333-4444-555555555558");
    assert_eq!(save(writing.clone()).await.0, 200);
    let hits = db.personal_readings(&scope, &Default::default()).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].item.url, note["body"]);
    assert!(
        db.reading_list(&scope, &Default::default())
            .unwrap()
            .is_empty()
    );
    assert!(db.reading_read(&scope, &hits[0].item.id).unwrap().is_none());
    let query = json!({"subject":subject,"id":hits[0].item.id});
    let (status, read) = send_dispatch(app.clone(), "/v1/links/read", &query, "fixture").await;
    assert_eq!(status, 200);
    assert_eq!(read["url"], note["body"]);
    let mut forget = query;
    forget["revision"] = json!(hits[0].item.revision);
    assert_eq!(
        send_dispatch(app.clone(), "/v1/links/forget", &forget, "fixture")
            .await
            .0,
        200
    );
    assert_eq!(save(writing).await.0, 200);
    assert!(
        db.personal_readings(&scope, &Default::default())
            .unwrap()
            .is_empty()
    );
    db.change_writing_policy(host, false, 1).unwrap();
    db.change_writing_policy(host, true, 2).unwrap();
    let (_, options) = send_dispatch(
        app,
        "/v1/links/choices",
        &json!({"subject":subject}),
        "fixture",
    )
    .await;
    assert_eq!(options, json!({"urls":[]}));
}

// spec[verify library.capture.persons-writing-only] spec[verify library.capture.prompt-links+2]
#[tokio::test]
async fn automatic_links_need_launch_evidence_and_the_original_grant() {
    use crate::writing_links::prompt;
    use vapor_store::reading::Scope;
    let (_dir, state, _, id) = observe_legacy_dispatch(Ok(None)).await;
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let article = "https://example.org/start";
    let scope = Scope {
        host: host.clone(),
        kind: "session".into(),
        id: id.clone(),
    };
    let count = || db.reading_list(&scope, &Default::default()).unwrap().len();
    db.change_writing_policy(host, true, 0).unwrap();
    assert!(db.change_writing_policy(host, false, 0).is_err());
    assert!(prompt(&state, article, false).await.is_none());
    let prepare = || prompt(&state, article, true);
    let task = state.get_task(&id).unwrap();
    assert!(!task.has_launch_evidence());
    prepare().await.unwrap().confirm(&state, &task).await;
    assert_eq!(count(), 0);
    let pending = prepare().await.unwrap();
    db.change_writing_policy(host, false, 1).unwrap();
    db.change_writing_policy(host, true, 2).unwrap();
    state
        .attach_task(&id, local_wrapper(&state))
        .await
        .unwrap()
        .unwrap();
    let task = state.get_task(&id).unwrap();
    assert!(task.has_launch_evidence());
    pending.confirm(&state, &task).await;
    assert_eq!(count(), 0);
    prepare().await.unwrap().confirm(&state, &task).await;
    assert_eq!(count(), 1);
}
