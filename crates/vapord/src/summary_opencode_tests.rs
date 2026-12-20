// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::sync::{Arc, Mutex};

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

// spec[verify helper.no-tools+3]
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

// spec[verify helper.small-tier+2] spec[verify helper.no-tools+3]
#[tokio::test]
async fn only_the_checked_local_weights_receive_one_tool_free_request() {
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
                move |Json(body): Json<Value>| async move {
                    if body == json!({"model":"zinc:roomy"}) {
                        let mut roomy = show();
                        roomy["model_info"]["llama.context_length"] = json!(65536);
                        return Json(roomy);
                    }
                    assert_eq!(body, json!({"model":"copper:small"}));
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
        let model = available(port, None, &prompt).await.unwrap();
        assert!(run_at(port, &model, 0, &original).await.is_err());
        let huge = "x".repeat(18000);
        let long = Input {
            response: &huge,
            ..input()
        };
        let long_prompt = digest::prompt(&long).unwrap();
        let roomy =
            json!({"name":"zinc:roomy","model":"zinc:roomy","size":2048,"digest":"c".repeat(64)});
        *tags.lock().unwrap() = json!({"models":[roomy, weights()]});
        let selected = available(port, None, &long_prompt).await.unwrap();
        assert_eq!(selected.id, "zinc:roomy");
        assert_eq!(available(port, None, &prompt).await.unwrap().id, model.id);
        *tags.lock().unwrap() = json!({"models":[weights()]});
        assert!(available(port, None, &long_prompt).await.is_none());
        assert!(run_at(port, &selected, 1, &long).await.is_err());
        assert!(model.context(&prompt).is_some());
        assert!(model.context(&long_prompt).is_none());
        assert!(
            run_at(
                port,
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
            assert!(run_at(port, &model, 1, &original).await.is_err());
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
            assert!(available(port, None, &prompt).await.is_none());
            assert!(run_at(port, &model, 1, &original).await.is_err());
        }
        assert!(calls.lock().unwrap().is_empty());
        *details.lock().unwrap() = show();
        let result = run_at(port, &model, 1, &original).await.unwrap();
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
