// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::sync::{Arc, Mutex};

async fn run_at(
    port: u16,
    preferred: Option<&str>,
    model: &LocalModel,
    max_microfuel: u64,
    input: &Input<'_>,
) -> Result<Attempt, &'static str> {
    prepare_at(port, preferred, model, max_microfuel, input)
        .await?
        .run()
        .await
}

fn input() -> Input<'static> {
    Input {
        turn: 1,
        previous_chapter: "",
        current_chapter: "",
        request: "Check the build.",
        response: "The build passed.",
    }
}

fn weights() -> Value {
    json!({"name":"copper:small","model":"copper:small","size":1024,"digest":"a".repeat(64)})
}

fn show() -> Value {
    json!({"capabilities":["completion","tools"],"model_info":{"llama.context_length":16384,
        "general.parameter_count":1_000_000_000}})
}

fn reply() -> Value {
    let answer = json!({"turn_summary":"The build passed.","chapter_title":"Build check",
        "chapter_summary":"The requested build succeeded.","starts_chapter":true,
        "finalized_chapter":null,"outcome":"done","asks":[]});
    json!({"model":"copper:small","done":true,"done_reason":"stop","prompt_eval_count":101,"eval_count":41,
        "message":{"role":"assistant","content":answer.to_string()}})
}

#[test]
fn local_usage_never_authenticates_another_model_or_a_tool_call() {
    let local = LocalModel {
        id: "copper:small".into(),
        device: Installed::parse(&weights())
            .unwrap()
            .checked(&show())
            .unwrap(),
    };
    let verify = |v: &Value| completion(v, &local, 8192, &input());
    for (key, invalid) in [
        ("eval_count", json!(0)),
        ("prompt_eval_count", json!(0)),
        ("eval_count", json!(-1)),
        ("eval_count", json!(OUTPUT + 1)),
        ("prompt_eval_count", json!(8180)),
        ("model", json!("elsewhere")),
        ("done", json!(false)),
        ("remote_host", json!("https://example.invalid")),
        ("error", json!("rejected")),
    ] {
        let mut response = reply();
        response[key] = invalid;
        assert!(verify(&response).is_err());
    }
    for field in ["role", "tool_calls", "content", "done_reason"] {
        let mut value = reply();
        match field {
            "done_reason" => value[field] = json!("length"),
            "tool_calls" => value["message"][field] = json!([{"name":"search"}]),
            _ => value["message"][field] = json!("invalid"),
        }
        let recorded = verify(&value).unwrap();
        assert!(recorded.digest.is_none());
        assert_eq!(recorded.usage.unwrap().output_tokens, 41);
    }
}

#[tokio::test]
async fn ambiguous_local_replies_cannot_supply_a_summary() {
    let app = Router::new()
        .route("/valid", get(|| async { r#"{"done":true}"# }))
        .route(
            "/duplicate",
            get(|| async { r#"{"done":false,"done":true}"# }),
        )
        .route(
            "/nested",
            get(|| async { r#"{"message":{"role":"tool","role":"assistant"}}"# }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let exercise = async {
        assert_eq!(
            request(port, "/valid", None, 4096).await,
            Some(json!({"done":true}))
        );
        for path in ["/duplicate", "/nested"] {
            assert!(request(port, path, None, 4096).await.is_none(), "{path}");
        }
    };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = exercise => {},
            _ = axum::serve(listener,app).into_future() => panic!("the loopback fixture stopped"),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn full_context_wins_then_one_shorter_turn_can_reach_the_same_checked_weights() {
    let tags = Arc::new(Mutex::new(json!({"models":[weights()]})));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route(
            "/api/tags",
            get({
                let tags = tags.clone();
                move || async move { Json(tags.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/api/show",
            post(|Json(body): Json<Value>| async move {
                let mut details = show();
                if body == json!({"model":"zinc:slow"}) {
                    // The first metadata check already completed. Advance
                    // only the timer for the stalled second one.
                    tokio::time::pause();
                    tokio::time::sleep(CHECK * 3).await;
                } else if body == json!({"model":"zinc:roomy"}) {
                    details["model_info"]["llama.context_length"] = json!(32768);
                } else {
                    assert_eq!(body, json!({"model":"copper:small"}));
                }
                Json(details)
            }),
        )
        .route(
            "/api/chat",
            post({
                let calls = calls.clone();
                move |Json(body): Json<Value>| async move {
                    calls.lock().unwrap().push(body);
                    let mut result = reply();
                    let text = result["message"]["content"].as_str().unwrap();
                    let mut answer: Value = serde_json::from_str(text).unwrap();
                    answer["starts_chapter"] = json!(false);
                    result["message"]["content"] = json!(answer.to_string());
                    Json(result)
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let exercise = async {
        let response = format!("{}Continue?", "[\"a\",\"b\",\"c\"],\n".repeat(535));
        let full = Input {
            turn: 4,
            request: "Explain the data",
            response: &response,
            previous_chapter: "Earlier work",
            current_chapter: "資料を確認",
        };
        let short = Input {
            response: "[\"a\",\"b\",\"c\"],\n[… middle omitted …]\nContinue?",
            ..full
        };
        // A complete fit later in the list must win over an earlier short one.
        let roomy = json!({"name":"zinc:roomy","size":2048,"digest":"b".repeat(64)});
        *tags.lock().unwrap() = json!({"models":[roomy, weights()]});
        let (model, chosen) = probe_at(port, None, &full, Some(&short)).await.unwrap();
        assert_eq!(model.id, "zinc:roomy");
        assert!(std::ptr::eq(chosen, &full));
        *tags.lock().unwrap() = json!({"models":[weights()]});
        assert!(probe_at(port, None, &full, None).await.is_none());
        let chapter = "界".repeat(2000);
        let wide = Input {
            previous_chapter: &chapter,
            current_chapter: &chapter,
            ..full
        };
        let still_wide = Input {
            response: short.response,
            ..wide
        };
        assert!(
            probe_at(port, None, &wide, Some(&still_wide))
                .await
                .is_none()
        );
        let (model, chosen) = probe_at(port, None, &full, Some(&short))
            .await
            .expect("short turn fits");
        assert_eq!(model.id, "copper:small");
        assert!(std::ptr::eq(chosen, &short));
        let slow = json!({"name":"zinc:slow","size":2048,"digest":"e".repeat(64)});
        *tags.lock().unwrap() = json!({"models":[slow, weights()]});
        let delayed = probe_at(port, None, &full, Some(&short)).await;
        tokio::time::resume();
        let (retained, excerpt) = delayed.expect("later timeout discarded a verified fit");
        assert_eq!(retained, model);
        assert!(std::ptr::eq(excerpt, &short));
        let mut changed = weights();
        changed["digest"] = json!("c".repeat(64));
        *tags.lock().unwrap() = json!({"models":[changed]});
        assert!(run_at(port, None, &model, 1, chosen).await.is_err());
        assert!(calls.lock().unwrap().is_empty());
        *tags.lock().unwrap() = json!({"models":[weights()]});
        let result = run_at(port, None, &model, 1, chosen).await.unwrap();
        assert!(result.digest.is_some());
        let sent = calls.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["model"], model.id);
        assert_eq!(sent[0]["think"], false);
        assert_eq!(sent[0]["keep_alive"], DEFAULT_KEEP_ALIVE);
        assert_eq!(
            sent[0]["messages"],
            json!([{"role":"user","content":digest::prompt(&short).unwrap()}])
        );
        assert!(sent[0].get("tools").is_none());
    };
    // The slow metadata probe spends CHECK on the paused clock. Leave the
    // same five seconds of real time for setup, identity checks and chat.
    timeout(CHECK + Duration::from_secs(5), async {
        tokio::select! {
            () = exercise => {},
            result = async { axum::serve(listener, app).await } => panic!("fixture stopped: {result:?}"),
        }
    }).await.unwrap();
}

#[tokio::test]
async fn only_the_checked_local_weights_receive_one_tool_free_request() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use vapor_search::history::DigestSource;
    use vapor_store::summaries::digest::Reserved;
    let allowed = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let tags = Arc::new(Mutex::new(json!({"models":[weights()]})));
    let details = Arc::new(Mutex::new(show()));
    let app = Router::new()
        .route(
            "/api/tags",
            get({
                let tags = tags.clone();
                move || async move { Json(tags.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/api/show",
            post({
                let details = details.clone();
                let allowed = allowed.clone();
                move |Json(body): Json<Value>| async move {
                    if body == json!({"model":"zinc:roomy"}) {
                        let mut roomy = show();
                        roomy["model_info"]["llama.context_length"] = json!(65536);
                        return Json(roomy);
                    }
                    assert_eq!(body, json!({"model":"copper:small"}));
                    // Model a grant withdrawn before the metadata reply.
                    allowed.store(false, Ordering::SeqCst);
                    Json(details.lock().unwrap().clone())
                }
            }),
        )
        .route(
            "/api/chat",
            post({
                let calls = calls.clone();
                move |headers: hyper::HeaderMap, Json(body): Json<Value>| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    calls.lock().unwrap().push(body);
                    Json(reply())
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    // Dropping the fixture also drops the server. A failed client can
    // never leave the test waiting for another request.
    let exercise = async {
        let original = input();
        let prompt = digest::prompt(&original).unwrap();
        let model = available(port, None, None, &prompt, None).await.unwrap();
        assert!(run_at(port, None, &model, 0, &original).await.is_err());
        let huge = "x".repeat(18000);
        let long = Input {
            response: &huge,
            ..input()
        };
        let long_prompt = digest::prompt(&long).unwrap();
        let roomy =
            json!({"name":"zinc:roomy","model":"zinc:roomy","size":2048,"digest":"c".repeat(64)});
        *tags.lock().unwrap() = json!({"models":[roomy, weights()]});
        let selected = available(port, None, None, &long_prompt, None)
            .await
            .unwrap();
        assert_eq!(selected.id, "zinc:roomy");
        assert_eq!(
            available(port, None, None, &prompt, None).await.unwrap().id,
            model.id
        );
        *tags.lock().unwrap() = json!({"models":[weights()]});
        assert!(
            available(port, None, None, &long_prompt, None)
                .await
                .is_none()
        );
        assert!(run_at(port, None, &selected, 1, &long).await.is_err());
        assert!(model.context(&prompt).is_some());
        assert!(model.context(&long_prompt).is_none());
        assert!(
            run_at(
                port,
                None,
                &model,
                1,
                &Input {
                    response: &huge,
                    ..input()
                }
            )
            .await
            .is_err()
        );
        for entry in [
            json!({"models":[weights(),weights()]}),
            json!({"models":[weights(),{"name":"copper:small","remote_model":"cloud"}]}),
            json!({"models":[]}),
            json!({"models":[{"name":"copper:small","size":1024,"digest":"b".repeat(64)}]}),
            json!({"models":[{"name":"copper:cloud","size":1024,"digest":"a".repeat(64)}]}),
        ] {
            *tags.lock().unwrap() = entry;
            assert!(run_at(port, None, &model, 1, &original).await.is_err());
        }
        *tags.lock().unwrap() = json!({"models":[weights()]});
        let mut cloud = show();
        cloud["remote_model"] = json!("remote");
        let mut large = show();
        large["model_info"]["general.parameter_count"] = json!(70_000_000_000u64);
        let mut unknown = show();
        unknown["model_info"]["general.parameter_count"] = Value::Null;
        let mut short = show();
        short["model_info"]["llama.context_length"] = json!(4096);
        for changed in [cloud, large, unknown, short] {
            *details.lock().unwrap() = changed;
            assert!(available(port, None, None, &prompt, None).await.is_none());
            assert!(run_at(port, None, &model, 1, &original).await.is_err());
        }
        assert!(calls.lock().unwrap().is_empty());
        *details.lock().unwrap() = show();
        // The earlier selection succeeded, but permission is rechecked at
        // reservation after /show. Refusal must drop the connection unsent.
        allowed.store(true, Ordering::SeqCst);
        let prepared = prepare_at(port, None, &model, 1, &original).await.unwrap();
        let source = DigestSource {
            session_id: "local".into(),
            exchange_id: "exchange".into(),
            source_revision: "revision".into(),
            turn: 1,
            previous_exchange_id: None,
            member_exchange_ids: vec![],
            local_status: None,
            started_at_secs: 0,
            project: None,
        };
        let reads = crate::prompt_history::chapter_reads::ChapterReads::default();
        let refused = reads
            .call_digest(
                &source,
                0,
                (original.request, original.response),
                async {
                    Ok(if allowed.load(Ordering::SeqCst) {
                        Reserved::Granted
                    } else {
                        Reserved::Refused("withdrawn")
                    })
                },
                || prepared.run(),
            )
            .await;
        assert!(matches!(refused, Err("withdrawn")));
        assert!(reads.pending("local").is_none());
        assert!(calls.lock().unwrap().is_empty());
        let result = run_at(port, None, &model, 1, &original).await.unwrap();
        assert_eq!(result.usage.unwrap().input_tokens, 101);
        assert_eq!(result.digest.unwrap().turn_summary, "The build passed.");
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let body = &calls[0];
        assert_eq!(
            body["messages"],
            json!([{"role":"user","content":digest::prompt(&original).unwrap()}])
        );
        assert_eq!(body["model"], model.id);
        assert_eq!(body["think"], false);
        assert_eq!(body["keep_alive"], DEFAULT_KEEP_ALIVE);
        assert_eq!(body["options"]["num_predict"], OUTPUT);
        assert_eq!(body["stream"], false);
        assert_eq!(body["format"]["additionalProperties"], false);
        assert!(body.get("tools").is_none());
        assert!(body.get("provider").is_none());
    };
    let server = async move { axum::serve(listener, app).await.unwrap() };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            ()=exercise=>{},
            ()=server=>panic!("the loopback fixture stopped"),
        }
    })
    .await
    .unwrap();
}

fn glimmer_weights() -> Value {
    json!({
        "name": "muse-glimmer-1.5:30b",
        "model": "muse-glimmer-1.5:30b",
        "size": 19_000_000_000_u64,
        "digest": "3f2693b5ab12fd2daa553a1ea6f1866cde3c0e3687283c31a637ffdff82e2edf"
    })
}

fn glimmer_show() -> Value {
    json!({
        "capabilities": ["completion", "vision", "tools", "thinking"],
        "model_info": {
            "muse_glimmer.context_length": 131072,
            "general.parameter_count": 27_854_794_240_u64
        }
    })
}

fn glimmer_reply() -> Value {
    let answer = json!({
        "turn_summary": "The build passed.",
        "chapter_title": "Build check",
        "chapter_summary": "The requested build succeeded.",
        "starts_chapter": true,
        "finalized_chapter": null,
        "outcome": "done",
        "asks": []
    });
    json!({
        "model": "muse-glimmer-1.5:30b",
        "done": true,
        "done_reason": "stop",
        "prompt_eval_count": 120,
        "eval_count": 42,
        "response": answer.to_string()
    })
}

#[test]
fn glimmer_completion_accepts_response_and_rejects_message_or_tool_calls() {
    let local = LocalModel {
        id: "muse-glimmer-1.5:30b".into(),
        device: Installed::parse(&glimmer_weights())
            .unwrap()
            .checked(&glimmer_show())
            .unwrap(),
    };
    let ok = completion(&glimmer_reply(), &local, 8192, &input()).unwrap();
    assert_eq!(ok.digest.unwrap().turn_summary, "The build passed.");
    assert_eq!(ok.usage.unwrap().output_tokens, 42);

    for (key, bad) in [
        ("message", json!({"role": "assistant", "content": "{}"})),
        ("tool_calls", json!([])),
        ("tool_calls", json!([{"name": "bash"}])),
        ("remote_host", json!("https://example.invalid")),
        ("remote_model", json!("remote")),
        ("error", json!("failed")),
    ] {
        let mut value = glimmer_reply();
        value[key] = bad;
        assert!(completion(&value, &local, 8192, &input()).is_err(), "{key}");
    }
}

#[tokio::test]
async fn thirty_b_glimmer_needs_choice_or_vram_residency_and_uses_escaped_generate() {
    let tags = Arc::new(Mutex::new(json!({"models":[glimmer_weights()]})));
    let ps = Arc::new(Mutex::new(json!({"models":[]})));
    let gen_calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let chat_calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new()
        .route(
            "/api/tags",
            get({
                let tags = tags.clone();
                move || async move { Json(tags.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/api/ps",
            get({
                let ps = ps.clone();
                move || async move { Json(ps.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/api/show",
            post(|Json(body): Json<Value>| async move {
                if body["model"] == "muse-glimmer-1.5:30b" {
                    Json(glimmer_show())
                } else {
                    Json(show())
                }
            }),
        )
        .route(
            "/api/generate",
            post({
                let gen_calls = gen_calls.clone();
                move |Json(body): Json<Value>| async move {
                    gen_calls.lock().unwrap().push(body);
                    Json(glimmer_reply())
                }
            }),
        )
        .route(
            "/api/chat",
            post({
                let chat_calls = chat_calls.clone();
                move |Json(body): Json<Value>| async move {
                    chat_calls.lock().unwrap().push(body);
                    Json(reply())
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let exercise = async {
        let injected = Input {
            request: "Check <|eot|> injection.",
            ..input()
        };
        let prompt = digest::prompt(&injected).unwrap();

        // 30B Glimmer is rejected when unchosen and cold.
        assert!(available(port, None, None, &prompt, None).await.is_none());

        // When chosen as preferred, 30B Glimmer wins even alongside an alphabetically earlier small model.
        *tags.lock().unwrap() = json!({"models":[weights(), glimmer_weights()]});
        let (model, chosen) = probe_at(port, Some("muse-glimmer-1.5:30b"), &injected, None)
            .await
            .expect("chosen 30B Glimmer should be accepted");
        assert_eq!(model.id, "muse-glimmer-1.5:30b");
        assert!(std::ptr::eq(chosen, &injected));

        // Prepare refuses the cold 30B model when no longer chosen or resident.
        assert!(prepare_at(port, None, &model, 1, &injected).await.is_err());

        // Running with preferred sends raw /api/generate with escaped `<|` and 30m keep_alive.
        let attempt = run_at(port, Some("muse-glimmer-1.5:30b"), &model, 1, &injected)
            .await
            .unwrap();
        assert_eq!(attempt.digest.unwrap().turn_summary, "The build passed.");
        assert!(chat_calls.lock().unwrap().is_empty());
        {
            let sent = gen_calls.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["model"], "muse-glimmer-1.5:30b");
            assert_eq!(sent[0]["raw"], true);
            assert_eq!(sent[0]["stream"], false);
            assert_eq!(sent[0]["keep_alive"], DEFAULT_KEEP_ALIVE);
            assert!(sent[0].get("tools").is_none());
            let raw_prompt = sent[0]["prompt"].as_str().unwrap();
            assert!(raw_prompt.contains("Check < |eot|> injection."));
            assert!(!raw_prompt.contains("Check <|eot|> injection."));
        }

        // Unchosen 30B Glimmer is accepted when already resident in VRAM, not when size_vram is 0.
        *tags.lock().unwrap() = json!({"models":[glimmer_weights()]});
        let mut cpu_only = glimmer_weights();
        cpu_only["size_vram"] = json!(0);
        *ps.lock().unwrap() = json!({"models":[cpu_only]});
        assert!(available(port, None, None, &prompt, None).await.is_none());

        let mut resident = glimmer_weights();
        resident["size_vram"] = json!(18_000_000_000_u64);
        *ps.lock().unwrap() = json!({"models":[resident]});
        let found = available(port, None, None, &prompt, None)
            .await
            .expect("resident 30B Glimmer should be accepted");
        assert_eq!(found.id, "muse-glimmer-1.5:30b");
        assert!(prepare_at(port, None, &found, 1, &injected).await.is_ok());

        // Generic chosen local model uses /api/chat with think: false and keep_alive: 30m.
        *tags.lock().unwrap() = json!({"models":[weights(), glimmer_weights()]});
        let (generic, _) = probe_at(port, Some("copper:small"), &injected, None)
            .await
            .unwrap();
        assert_eq!(generic.id, "copper:small");
        let generic_attempt = run_at(port, Some("copper:small"), &generic, 1, &injected)
            .await
            .unwrap();
        assert!(generic_attempt.digest.is_some());
        let chat = chat_calls.lock().unwrap();
        assert_eq!(chat.len(), 1);
        assert_eq!(chat[0]["model"], "copper:small");
        assert_eq!(chat[0]["think"], false);
        assert_eq!(chat[0]["keep_alive"], DEFAULT_KEEP_ALIVE);
        assert!(chat[0].get("raw").is_none());
        assert!(chat[0].get("tools").is_none());
    };
    let server = async move { axum::serve(listener, app).await.unwrap() };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = exercise => {},
            () = server => panic!("the loopback fixture stopped"),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unchosen_resident_large_model_caps_context_to_avoid_reload() {
    let ps = Arc::new(Mutex::new(json!({"models":[]})));
    let gen_calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async { Json(json!({"models":[glimmer_weights()]})) }),
        )
        .route(
            "/api/ps",
            get({
                let ps = ps.clone();
                move || async move { Json(ps.lock().unwrap().clone()) }
            }),
        )
        .route("/api/show", post(|| async { Json(glimmer_show()) }))
        .route(
            "/api/generate",
            post({
                let gen_calls = gen_calls.clone();
                move |Json(body): Json<Value>| async move {
                    gen_calls.lock().unwrap().push(body);
                    Json(glimmer_reply())
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let exercise = async {
        let medium = "x".repeat(8000);
        let fit_16k = Input {
            response: &medium,
            ..input()
        };
        let huge = "x".repeat(18000);
        let need_32k = Input {
            response: &huge,
            ..input()
        };

        // An unchosen resident 30B model loaded with under 16,384 context is rejected.
        let mut small_ctx = glimmer_weights();
        small_ctx["size_vram"] = json!(18_000_000_000_u64);
        small_ctx["context_length"] = json!(8192);
        *ps.lock().unwrap() = json!({"models":[small_ctx]});
        assert!(probe_at(port, None, &input(), None).await.is_none());

        // An unchosen resident 30B model loaded at 16,384 caps num_ctx at 16,384 and rejects 32K prompts.
        let mut resident_16k = glimmer_weights();
        resident_16k["size_vram"] = json!(18_000_000_000_u64);
        resident_16k["context_length"] = json!(16_384);
        *ps.lock().unwrap() = json!({"models":[resident_16k]});
        assert!(probe_at(port, None, &need_32k, None).await.is_none());

        let (capped, _) = probe_at(port, None, &fit_16k, None)
            .await
            .expect("16K prompt should fit resident 16K context");
        assert_eq!(capped.id, "muse-glimmer-1.5:30b");
        assert_eq!(capped.device.context, 16_384);
        assert!(prepare_at(port, None, &capped, 1, &need_32k).await.is_err());

        let attempt = run_at(port, None, &capped, 1, &fit_16k).await.unwrap();
        assert!(attempt.digest.is_some());
        assert_eq!(gen_calls.lock().unwrap()[0]["options"]["num_ctx"], 16_384);

        // The person's explicitly chosen preferred 30B model still uses up to CONTEXT.
        let (chosen, _) = probe_at(port, Some("muse-glimmer-1.5:30b"), &need_32k, None)
            .await
            .expect("preferred 30B model should allow 32K prompt");
        assert_eq!(
            chosen.device.context,
            vapor_providers::opencode::routing::CONTEXT
        );
        let chosen_attempt = run_at(port, Some("muse-glimmer-1.5:30b"), &chosen, 1, &need_32k)
            .await
            .unwrap();
        assert!(chosen_attempt.digest.is_some());
        assert_eq!(gen_calls.lock().unwrap()[1]["options"]["num_ctx"], 32_768);
    };
    let server = async move { axum::serve(listener, app).await.unwrap() };
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = exercise => {},
            () = server => panic!("the loopback fixture stopped"),
        }
    })
    .await
    .unwrap();
}
