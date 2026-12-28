// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vapor_providers::opencode::{
    request::Automation,
    routing::ZdrDirectory,
    search::{SearchFilter, SearchSignals},
};

const SESSION: &str = "disposable-local-capability";
const GRANT: &str = "synthetic-upstream-credential";
const ID: &str = "0123456789abcdef0123456789abcdef";
const MODEL: &str = "mistralai/mistral-5-flash";

const SECOND: &str = "z-ai/glm-5.3-flash";

fn with_second(mut catalog: Value) -> Value {
    let mut second = catalog["data"][0].clone();
    second["id"] = json!(SECOND);
    second["name"] = json!("GLM 5.3 Flash");
    second["canonical_slug"] = json!("z-ai/glm-5.3-flash-20260826");
    second["pricing"]["prompt"] = json!("0.0000002");
    catalog["data"].as_array_mut().unwrap().push(second);
    catalog
}

fn second_zdr(mut directory: Value) -> Value {
    let mut second = directory["data"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    second["name"] = json!("GLM | z-ai/glm-5.3-flash");
    second["model_id"] = json!(SECOND);
    second["tag"] = json!("glm/zdr");
    second["pricing"]["prompt"] = json!("0.0000002");
    directory["data"].as_array_mut().unwrap().push(second);
    directory
}

fn models() -> Value {
    json!({"data":[{"id":MODEL,"name":"Mistral 5 Flash","canonical_slug":"mistralai/mistral-5-flash-20261217","is_open_weight":true,
        "context_length":131072,"supported_parameters":["tools","max_tokens"],
        "architecture":{"input_modalities":["text"],"output_modalities":["text"]},
        "pricing":{"prompt":"0.0000001","completion":"0.0000005"}}]})
}

fn zdr_listing() -> Value {
    let mut listing = summary::listing();
    listing["data"].as_array_mut().unwrap().push(json!({
        "name": format!("Mistral | {MODEL}"),
        "model_id": MODEL,
        "tag": "mistral/zdr",
        "safety_retention": false,
        "status": 0,
        "context_length": 131072,
        "max_completion_tokens": 4096,
        "supported_parameters": ["tools", "max_tokens"],
        "pricing": {"prompt": "0.0000001", "completion": "0.0000005", "discount": 0}
    }));
    listing
}

fn catalog() -> Catalog {
    let raw = Catalog::parse(&models()).unwrap();
    let zdr = ZdrDirectory::parse(&zdr_listing()).unwrap();
    raw.apply_zdr(&zdr, true)
}

fn ledger(root: &std::path::Path) -> Wallet {
    let wallet = Wallet(root.into());
    wallet
        .update(|l| {
            l.connection = Some(ID.into());
            l.limit = Usd::budget("1");
            Ok(())
        })
        .unwrap();
    wallet
}

#[derive(Clone, Copy)]
enum Outcome {
    Complete,
    CompleteWithoutInlineUsage,
    CompleteWithoutDone,
    DoneWithoutFinish,
    TrailingUsage,
    TrailingTruncated,
    TrailingToolCall,
    DirectBilling,
    Interrupted,
    InterruptedOnce,
    Declined,
    Changed,
    Unavailable,
    WrongModel,
    Truncated,
    ToolCall,
    Expired,
    HiddenBalance,
    BalanceUnavailable,
    SummaryReceipt,
    NoZdr,
    ZdrDropped,
    Picker,
}

struct Fixture {
    host: SocketAddr,
    calls: Arc<AtomicUsize>,
    credits: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Fixture {
    async fn serve(wallet: Wallet, mode: Outcome) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let host = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let credits = Arc::new(AtomicUsize::new(10));
        let balance = credits.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok(Ok((socket, _))) =
                    timeout(Duration::from_secs(120), listener.accept()).await
                else {
                    break;
                };
                let handler = service_fn(|req: Request<Incoming>| {
                    let wallet = wallet.clone();
                    let count = count.clone();
                    let balance = balance.clone();
                    async move {
                        let path = req.uri().path_and_query().unwrap().to_string();
                        if path == "/api/v1/auth/keys" {
                            assert!(!req.headers().contains_key(header::AUTHORIZATION));
                            return Ok::<_, Infallible>(response(
                                StatusCode::OK,
                                json!({"key":GRANT}),
                            ));
                        }
                        assert_eq!(
                            req.headers()[header::AUTHORIZATION],
                            format!("Bearer {GRANT}")
                        );
                        let result = match path.as_str() {
                            "/api/v1/endpoints/zdr" => {
                                let listing = if matches!(mode, Outcome::NoZdr)
                                    || (matches!(mode, Outcome::ZdrDropped)
                                        && count.load(Ordering::SeqCst) > 0)
                                {
                                    summary::listing()
                                } else if matches!(mode, Outcome::Picker) {
                                    second_zdr(zdr_listing())
                                } else {
                                    zdr_listing()
                                };
                                response(StatusCode::OK, listing)
                            }
                            "/api/v1/models?category=programming" => {
                                response(StatusCode::OK, models())
                            }
                            "/api/v1/key"
                                if matches!(mode, Outcome::Unavailable)
                                    && count.load(Ordering::SeqCst) > 0 =>
                            {
                                response(StatusCode::UNAUTHORIZED, json!({}))
                            }
                            "/api/v1/credits"
                                if matches!(mode, Outcome::WrongModel)
                                    && count.load(Ordering::SeqCst) > 0 =>
                            {
                                response(StatusCode::PAYMENT_REQUIRED, json!({}))
                            }
                            "/api/v1/key" => response(
                                StatusCode::OK,
                                json!({"data":{"usage_weekly":0,"byok_usage_weekly":0,
                                "limit_remaining":null,"is_management_key":false,"budgets":[]}}),
                            ),
                            "/api/v1/models/user" => {
                                let mut catalog = models();
                                if matches!(mode, Outcome::Picker) {
                                    catalog = with_second(catalog);
                                }
                                if matches!(mode, Outcome::Changed) {
                                    catalog["data"][0]["canonical_slug"] =
                                        json!("mistralai/unreviewed");
                                }
                                response(StatusCode::OK, catalog)
                            }
                            "/api/v1/credits" if matches!(mode, Outcome::Expired) => {
                                response(StatusCode::UNAUTHORIZED, json!({}))
                            }
                            "/api/v1/credits" if matches!(mode, Outcome::HiddenBalance) => {
                                response(StatusCode::FORBIDDEN, json!({}))
                            }
                            "/api/v1/credits" if matches!(mode, Outcome::BalanceUnavailable) => {
                                response(StatusCode::BAD_GATEWAY, json!({}))
                            }
                            "/api/v1/credits" => response(
                                StatusCode::OK,
                                json!({"data":{"total_credits":balance.load(Ordering::SeqCst),"total_usage":1}}),
                            ),
                            "/api/v1/generation?id=gen-fixture-0" => response(
                                StatusCode::OK,
                                json!({"data":{
                                "id":"gen-fixture-0","model":MODEL,"total_cost":0.014,"is_byok":false,"cancelled":true}}),
                            ),
                            "/api/v1/chat/completions" => {
                                let step = count.fetch_add(1, Ordering::SeqCst);
                                let held = wallet.read().unwrap().pending.unwrap();
                                let body: Value = serde_json::from_slice(
                                    &req.into_body().collect().await.unwrap().to_bytes(),
                                )
                                .unwrap();
                                assert_eq!(body["model"], held.model);
                                if body["model"] == "deepseek/deepseek-v4-flash" {
                                    if matches!(mode, Outcome::Declined) {
                                        return Ok(response(
                                            StatusCode::PAYMENT_REQUIRED,
                                            json!({}),
                                        ));
                                    }
                                    assert_eq!(body["provider"]["only"], json!(["cohere/fp8"]));
                                    assert_eq!(body["provider"]["data_collection"], "deny");
                                    assert_eq!(body["provider"]["zdr"], true);
                                    assert_eq!(body["provider"]["allow_fallbacks"], false);
                                    assert_eq!(body["provider"]["max_price"]["prompt"], "0.070");
                                    assert_eq!(body["max_tokens"], 1536);
                                    assert!(body.get("tools").is_none());
                                    assert_eq!(held.maximum.microfuel(), 480_256);
                                    let answer = json!({"turn_summary":"The retry passed.",
                                        "chapter_title":"Upload retry","chapter_summary":"Both workers finished.",
                                        "finalized_chapter":null,"starts_chapter":true,"outcome":"done","asks":[]});
                                    let content = if matches!(mode, Outcome::WrongModel) {
                                        "bad json".into()
                                    } else {
                                        answer.to_string()
                                    };
                                    let first = json!({"id":"gen-fixture-0","model":held.model,
                                        "choices":[{"delta":{"content":content},"finish_reason":null}]});
                                    let mut receipt = json!({"id":"gen-fixture-0","model":held.model,
                                        "choices":[{"delta":{},"finish_reason":"stop"}],
                                        "usage":{"prompt_tokens":500,"completion_tokens":100,
                                            "cost":"0.000049","is_byok":false}});
                                    if matches!(mode, Outcome::Truncated) {
                                        receipt["usage"]["completion_tokens"] = json!(0);
                                        receipt["choices"][0]["finish_reason"] =
                                            json!("content_filter");
                                    }
                                    let mut wire = format!("data: {first}\n\n");
                                    if matches!(mode, Outcome::SummaryReceipt) {
                                        // The answer stops before OpenRouter repeats the stop
                                        // on a content-free choice with the final usage.
                                        let mut stop = receipt.clone();
                                        stop.as_object_mut().unwrap().remove("usage");
                                        wire.push_str(&format!("data: {stop}\n\n"));
                                    }
                                    if !matches!(mode, Outcome::Interrupted) {
                                        wire.push_str(&format!(
                                            "data: {receipt}\n\ndata: [DONE]\n\n"
                                        ));
                                    }
                                    return Ok(Response::builder()
                                        .header(header::CONTENT_TYPE, "text/event-stream")
                                        .body(Full::new(Bytes::from(wire)).boxed_unsync())
                                        .unwrap());
                                }
                                let charge = 0.003;
                                let answer = if matches!(mode, Outcome::Picker) && step == 1 {
                                    "switched-result"
                                } else {
                                    "fixture-result"
                                };
                                let (expected, price, hold, tag) =
                                    if matches!(mode, Outcome::Picker) && step == 1 {
                                        (SECOND, "0.200", "$0.028262400", "glm/zdr")
                                    } else {
                                        (MODEL, "0.100", "$0.015155200", "mistral/zdr")
                                    };
                                assert_eq!(body["model"], expected);
                                assert_eq!(held.maximum.precise(), hold);
                                assert_eq!(body["provider"]["max_price"]["prompt"], price);
                                assert_eq!(body["provider"]["allow_fallbacks"], false);
                                if matches!(mode, Outcome::NoZdr) {
                                    assert!(body["provider"].get("zdr").is_none());
                                    assert!(body["provider"].get("data_collection").is_none());
                                    assert!(body["provider"].get("only").is_none());
                                } else {
                                    assert_eq!(body["provider"]["zdr"], true);
                                    assert_eq!(body["provider"]["data_collection"], "deny");
                                    assert_eq!(body["provider"]["only"], json!([tag]));
                                }
                                assert_eq!(body["max_tokens"], 4096);
                                let private = json!({"error":{"message":GRANT}});
                                match mode {
                                    Outcome::Declined if count.load(Ordering::SeqCst) == 1 => {
                                        response(StatusCode::PAYMENT_REQUIRED, private)
                                    }
                                    Outcome::Unavailable => {
                                        response(StatusCode::BAD_GATEWAY, private)
                                    }
                                    _ => {
                                        let model = if matches!(mode, Outcome::WrongModel) {
                                            "wrong/model"
                                        } else {
                                            expected
                                        };
                                        let generation = format!("gen-fixture-{step}");
                                        let event = json!({"id":generation,"model":model,
                                            "object":"chat.completion.chunk","created":1,
                                            "choices":[{"index":0,"delta":{"role":"assistant","content":answer},"finish_reason":null}]});
                                        let finish = match mode {
                                            Outcome::Truncated | Outcome::TrailingTruncated => {
                                                "length"
                                            }
                                            Outcome::ToolCall | Outcome::TrailingToolCall => {
                                                "tool_calls"
                                            }
                                            _ => "stop",
                                        };
                                        let mut receipt = json!({"id":generation,"model":model,
                                            "object":"chat.completion.chunk","created":1,
                                            "choices":[{"index":0,"delta":{},"finish_reason":finish}],
                                            "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,"cost":charge,"is_byok":false}});
                                        if matches!(mode, Outcome::DirectBilling) {
                                            receipt["usage"] = json!({"cost":0,"is_byok":true,
                                                "cost_details":{"upstream_inference_cost":0.03}});
                                        }
                                        let mut wire = format!("data: {event}\n\n");
                                        if matches!(mode, Outcome::DoneWithoutFinish) {
                                            wire.push_str("data: [DONE]\n\n");
                                        } else if matches!(mode, Outcome::CompleteWithoutDone) {
                                            wire.push_str(&format!("data: {receipt}\n\n"));
                                        } else if matches!(
                                            mode,
                                            Outcome::CompleteWithoutInlineUsage
                                        ) {
                                            let terminal = json!({"id":generation,"model":model,
                                                "object":"chat.completion.chunk","created":1,
                                                "choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":finish}]});
                                            wire.push_str(&format!(
                                                "data: {terminal}\n\ndata: [DONE]\n\n"
                                            ));
                                        } else if matches!(
                                            mode,
                                            Outcome::TrailingUsage
                                                | Outcome::TrailingTruncated
                                                | Outcome::TrailingToolCall
                                        ) {
                                            let terminal = json!({"id":generation,"model":model,
                                                "object":"chat.completion.chunk","created":1,
                                                "choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":finish,"native_finish_reason":finish}]});
                                            let accounting = json!({"id":generation,"model":model,
                                                "object":"chat.completion.chunk","created":1,
                                                "choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":finish,"native_finish_reason":finish}],
                                                "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,"cost":charge,"is_byok":false,"cost_details":{"upstream_inference_cost":null}}});
                                            wire.push_str(&format!(
                                                "data: {terminal}\n\ndata: {accounting}\n\ndata: [DONE]\n\n"
                                            ));
                                        } else if !(matches!(mode, Outcome::Interrupted)
                                            || (matches!(mode, Outcome::InterruptedOnce)
                                                && step == 0))
                                        {
                                            wire.push_str(&format!(
                                                "data: {receipt}\n\ndata: [DONE]\n\n"
                                            ));
                                        }
                                        Response::builder()
                                            .header(header::CONTENT_TYPE, "text/event-stream")
                                            .body(Full::new(Bytes::from(wire)).boxed_unsync())
                                            .unwrap()
                                    }
                                }
                            }
                            _ => panic!("unexpected endpoint"),
                        };
                        Ok::<_, Infallible>(result)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), handler)
                    .await;
            }
        });
        Self {
            host,
            calls,
            credits,
            handle,
        }
    }

    fn cloud(&self, wallet: Wallet) -> Cloud {
        Cloud {
            wallet,
            router: Router::Fixture(self.host),
            login: Login::new(ID, GRANT.as_bytes()).unwrap(),
            catalog: catalog(),
            model: MODEL.into(),
            switches: Vec::new(),
            zdr: true,
        }
    }
}

async fn request(
    session: &Arc<Session>,
    listener: &TcpListener,
    token: &str,
    extra: &str,
) -> String {
    request_prompt(session, listener, token, extra, "private synthetic prompt").await
}

async fn request_prompt(
    session: &Arc<Session>,
    listener: &TcpListener,
    token: &str,
    extra: &str,
    prompt: &str,
) -> String {
    request_model(
        session,
        listener,
        token,
        extra,
        prompt,
        session.target.model(),
    )
    .await
}

async fn request_model(
    session: &Arc<Session>,
    listener: &TcpListener,
    token: &str,
    extra: &str,
    prompt: &str,
    model: &str,
) -> String {
    let addr = listener.local_addr().unwrap();
    let query = json!({"model":model,"stream":true,"messages":[{"role":"user","content":prompt}]})
        .to_string();
    let ((), reply) = tokio::join!(
        async {
            let (socket, peer) = timeout(Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
            session.serve(socket, peer).await;
        },
        async {
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let wire = format!(
                "POST /api/v1/chat/completions HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{query}",
                query.len()
            );
            client.write_all(wire.as_bytes()).await.unwrap();
            let mut reply = String::new();
            timeout(Duration::from_secs(10), client.read_to_string(&mut reply))
                .await
                .unwrap()
                .unwrap();
            reply
        }
    );
    assert!(!reply.contains(GRANT));
    reply
}

async fn session(target: Target) -> (Arc<Session>, TcpListener) {
    session_with(target, SessionPolicy::default()).await
}

async fn session_with(target: Target, policy: SessionPolicy) -> (Arc<Session>, TcpListener) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let client = Client::new(std::process::id(), SESSION, listener.local_addr().unwrap()).unwrap();
    (
        Arc::new(Session {
            selected: watch::Sender::new(target.model().into()),
            target,
            client,
            policy,
            last_paid: Mutex::new(None),
            works: watch::Sender::new(false),
            asked: watch::Sender::default(),
        }),
        listener,
    )
}

// [prompt.choice] [usage.actions]
#[test]
fn a_folder_bound_during_model_startup_blocks_the_prepared_prompt() {
    use vapor_providers::connections::{Edit, edit};

    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let connection = serde_json::from_value(json!({
        "id": "work", "source": "codex-api", "model": "team", "payer": "Team",
        "credential_env": "EXAMPLE_API_KEY"
    }))
    .unwrap();
    edit(home, Edit::Add(connection)).unwrap();
    check_unbound(home, None, &[]).unwrap();
    let mut tui = Command::new(home.join("missing-opencode"));
    tui.arg("--prompt=Check the build");
    // A folder rule arrives while the server loads the selected model.
    edit(
        home,
        Edit::Bind {
            id: "work".into(),
            path: std::env::current_dir().unwrap(),
        },
    )
    .unwrap();
    let refused = check_unbound(home, None, &[]).unwrap_err();
    assert_eq!(spawn_tui(home, tui).unwrap_err(), refused);
}

#[tokio::test]
async fn broker_binds_the_launchers_socket_and_process_lifetime() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let pid = std::process::id();
    let mut client = Client::new(pid, SESSION, address).unwrap();
    let socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let source = socket.local_addr().unwrap();
    let (_server, remote) = timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source, remote);
    assert!(client.owns(source));
    assert_eq!(
        *client.child.lock().unwrap(),
        Some((pid, client.birth.clone()))
    );
    assert!(!client.owns(address));
    client.birth.push('x');
    assert!(!client.owns(source));
}

#[tokio::test]
async fn authenticated_broker_charges_once_and_never_copies_a_prompt_or_credential() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    for (token, header) in [
        ("wrong", ""),
        (SESSION, "Origin: http://localhost\r\n"),
        (SESSION, "Authorization: Bearer second\r\n"),
    ] {
        let reply = request(&s, &l, token, header).await;
        assert!(reply.contains(REFUSED));
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    assert_eq!(*s.asked.borrow(), None);
    let reply = request(&s, &l, SESSION, "").await;
    assert_eq!(
        s.asked.borrow().as_deref(),
        Some("private synthetic prompt")
    );
    assert!(
        reply.contains("fixture-result") && reply.contains(MODEL) && reply.contains("[DONE]"),
        "{reply}"
    );
    assert_eq!(wallet.read().unwrap().spent.precise(), "$0.003000000");
    assert!(request(&s, &l, SESSION, "").await.contains(DUPLICATE));
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    let file = std::fs::read_to_string(root.path().join("allowance.json")).unwrap();
    for value in [GRANT, SESSION, "private synthetic prompt", "fixture-result"] {
        assert!(!file.contains(value));
    }
}

#[tokio::test]
async fn broker_settles_openrouter_trailing_usage_chunk_with_repeated_choice() {
    let manual = SessionPolicy {
        automation: Automation::MANUAL,
        approval_mode: crate::approvals::ApprovalMode::Off,
    };
    for (mode, policy, expected_works, expect_limit_error) in [
        (
            Outcome::TrailingUsage,
            SessionPolicy::default(),
            false,
            false,
        ),
        (Outcome::TrailingTruncated, manual, false, true),
        (
            Outcome::TrailingTruncated,
            SessionPolicy::default(),
            true,
            false,
        ),
        (
            Outcome::TrailingToolCall,
            SessionPolicy::default(),
            true,
            false,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let wallet = ledger(root.path());
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let (s, l) = session_with(Target::Cloud(fixture.cloud(wallet.clone())), policy).await;
        let reply = request(&s, &l, SESSION, "").await;
        assert!(
            reply.contains("fixture-result") && reply.contains(MODEL) && reply.contains("[DONE]"),
            "{reply}"
        );
        if expect_limit_error {
            assert!(
                reply.contains("Reached the output limit") && !reply.contains("\"length\""),
                "{reply}"
            );
        } else {
            assert!(!reply.contains("\"error\""), "{reply}");
        }
        assert_eq!(*s.works.borrow(), expected_works);
        let ledger = wallet.read().unwrap();
        assert_eq!(ledger.spent.precise(), "$0.003000000");
        assert!(ledger.pending.is_none());
    }
}

#[tokio::test]
async fn auto_continuation_forwards_length_and_honors_weekly_allowance() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    // Hold per request is $0.0151552; a $0.02 limit allows two $0.003 requests
    // (leaving $0.014 after the second) so a third continuation hits EXHAUSTED.
    wallet
        .update(|l| {
            l.limit = Usd::budget("0.02");
            Ok(())
        })
        .unwrap();
    let fixture = Fixture::serve(wallet.clone(), Outcome::TrailingTruncated).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;

    let first = request_prompt(&s, &l, SESSION, "", "initial prompt").await;
    assert!(
        first.contains("fixture-result")
            && first.contains("\"length\"")
            && !first.contains("\"error\""),
        "{first}"
    );
    assert!(*s.works.borrow());

    let second = request_prompt(&s, &l, SESSION, "", "continue after length").await;
    assert!(
        second.contains("fixture-result")
            && second.contains("\"length\"")
            && !second.contains("\"error\""),
        "{second}"
    );
    assert_eq!(wallet.read().unwrap().spent.precise(), "$0.006000000");

    let third = request_prompt(&s, &l, SESSION, "", "third continuation exceeds allowance").await;
    assert!(third.contains(EXHAUSTED), "{third}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    assert!(wallet.read().unwrap().pending.is_none());
}

#[tokio::test]
async fn a_summary_charges_its_receipt_even_for_bad_json_and_holds_a_lost_reply() {
    use summary::SummaryRoute;
    let input = vapor_providers::digest::Input {
        turn: 1,
        request: "Test both workers.",
        response: "Both passed.",
        current_chapter: "",
        previous_chapter: "",
    };
    for mode in [
        Outcome::Complete,
        Outcome::SummaryReceipt,
        Outcome::WrongModel,
        Outcome::Interrupted,
        Outcome::Declined,
        Outcome::Truncated,
    ] {
        let root = tempfile::tempdir().unwrap();
        let wallet = ledger(root.path());
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let prepare = |max| {
            let cloud = fixture.cloud(wallet.clone());
            SummaryRoute::check(cloud.wallet, cloud.router, cloud.login, max)
        };
        assert!(prepare(1).await.is_none());
        let route = prepare(2_000_000).await.unwrap();
        assert!(wallet.busy().unwrap());
        drop(route);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        assert!(wallet.read().unwrap().pending.is_none());
        let expanded = "\u{1}".repeat(15_000);
        let invalid = vapor_providers::digest::Input {
            request: &expanded,
            ..input
        };
        assert!(prepare(2_000_000).await.unwrap().write(&invalid).is_err());
        let send = prepare(2_000_000).await.unwrap().write(&input).unwrap();
        assert!(wallet.read().unwrap().pending.is_none());
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        let result = send.await;
        let ledger = wallet.read().unwrap();
        if matches!(mode, Outcome::Declined) {
            let (attempt, charge) = result.expect("known rejection releases both holds");
            assert_eq!(charge, 0);
            assert!(attempt.digest.is_none() && attempt.usage.is_none());
            assert!(ledger.pending.is_none());
        } else if matches!(mode, Outcome::Interrupted) {
            assert!(result.is_err());
            assert_eq!(
                ledger.pending.unwrap().generation.as_deref(),
                Some("gen-fixture-0")
            );
            assert!(prepare(2_000_000).await.is_none());
        } else {
            let (attempt, charge) = result.unwrap();
            assert_eq!(charge, 4_900);
            assert_eq!(ledger.spent.microfuel(), charge);
            assert!(ledger.pending.is_none());
            if matches!(mode, Outcome::Complete | Outcome::SummaryReceipt) {
                let digest = attempt.digest.unwrap();
                assert_eq!(digest.chapter_title, "Upload retry");
                assert_eq!(digest.turn_summary, "The retry passed.");
            } else {
                assert!(attempt.digest.is_none());
            }
        }
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn checkout_cannot_overlap_a_request_or_use_an_expired_login() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let before = wallet.snapshot().unwrap();
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    for mode in [
        Outcome::HiddenBalance,
        Outcome::Expired,
        Outcome::BalanceUnavailable,
    ] {
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let account = super::super::Account {
            wallet: wallet.clone(),
            router: Router::Fixture(fixture.host),
        };
        let other = wallet.exclusive().unwrap();
        let blocked = account
            .credits(&login, || panic!("checkout overlapped another request"))
            .await;
        assert!(blocked.unwrap_err().contains("in progress"));
        drop(other);

        let mut opened = false;
        let outcome = account
            .credits(&login, || {
                assert!(wallet.busy().unwrap());
                opened = true;
                Ok(())
            })
            .await;
        if matches!(mode, Outcome::HiddenBalance) {
            // A workspace can allow inference while hiding account totals.
            assert!(opened);
            assert!(outcome.is_ok());
        } else {
            assert!(!opened);
            let message = outcome.unwrap_err();
            assert!(message.contains(if matches!(mode, Outcome::Expired) {
                "vapor opencode login"
            } else {
                "Could not refresh"
            }));
        }
        assert!(!wallet.busy().unwrap());
        assert_eq!(wallet.snapshot().unwrap(), before);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    }
}

async fn check_review_before_checkout(wallet: &Wallet, fixture: &Fixture) {
    let account = super::super::Account {
        wallet: wallet.clone(),
        router: Router::Fixture(fixture.host),
    };
    let before = wallet.snapshot().unwrap();
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    let message = account
        .credits(&login, || panic!("checkout opened during review"))
        .await
        .err()
        .unwrap();
    assert!(message.contains("vapor opencode resolve"));
    assert!(!message.contains("gen-fixture"));
    assert_eq!(wallet.snapshot().unwrap(), before);
}

#[tokio::test]
async fn a_zero_credit_charge_can_exceed_the_hold_and_pause_routing() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::DirectBilling).await;
    let cloud = fixture.cloud(wallet.clone());
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let _ = request(&s, &l, SESSION, "").await;
    let state = wallet.read().unwrap();
    assert!(state.pending.is_none());
    assert_eq!(state.spent, Usd::budget("0.03").unwrap());
    assert!(state.paused);
    assert!(matches!(cloud.reserve(MODEL).await, Err(PAUSED)));
    check_review_before_checkout(&wallet, &fixture).await;
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn two_terminals_cannot_both_reserve_the_final_cents() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    wallet
        .update(|l| {
            l.limit = Usd::budget("0.02");
            Ok(())
        })
        .unwrap();
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let left = fixture.cloud(wallet.clone());
    let right = fixture.cloud(wallet.clone());
    let (a, b) = tokio::join!(left.reserve(MODEL), right.reserve(MODEL));
    assert_ne!(a.is_ok(), b.is_ok());
    let held = a.or(b).unwrap();
    assert_eq!(wallet.read().unwrap().pending.unwrap().number, held.number);
    let n = held.number;
    drop(held);
    assert_eq!(right.reserve(MODEL).await.err(), Some(PENDING));
    wallet
        .update(|l| l.settle(n, Usd::budget("0.01").unwrap(), false))
        .unwrap();
    assert!(matches!(left.reserve(MODEL).await, Err(EXHAUSTED)));
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_an_answer_that_calls_a_tool_leaves_the_model_at_work() {
    let manual = SessionPolicy {
        automation: Automation::MANUAL,
        approval_mode: crate::approvals::ApprovalMode::Off,
    };
    for (mode, policy, works) in [
        (Outcome::ToolCall, manual, true),
        (Outcome::Complete, manual, false),
        (Outcome::Truncated, manual, false),
        (Outcome::Truncated, SessionPolicy::default(), true),
        (Outcome::Interrupted, manual, false),
        (Outcome::Declined, manual, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let wallet = ledger(root.path());
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let (s, l) = session_with(Target::Cloud(fixture.cloud(wallet)), policy).await;
        let mut seen = s.works.subscribe();
        request(&s, &l, SESSION, "").await;
        assert!(seen.has_changed().unwrap());
        assert_eq!(*seen.borrow_and_update(), works);
    }
}

#[tokio::test]
async fn truncated_answer_accounts_for_the_receipt_without_requesting_more_tokens() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Truncated).await;
    let manual = SessionPolicy {
        automation: Automation::MANUAL,
        approval_mode: crate::approvals::ApprovalMode::Off,
    };
    let (s, l) = session_with(Target::Cloud(fixture.cloud(wallet.clone())), manual).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert!(reply.contains("output limit"), "{reply}");
    assert!(!reply.contains("length"));
    let paid = wallet.read().unwrap();
    assert!(paid.pending.is_none());
    assert_eq!(paid.spent.precise(), "$0.003000000");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reject_a_changed_model_before_sending() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Changed).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    assert!(wallet.read().unwrap().pending.is_none());
    assert!(reply.contains("Start OpenCode again"), "{reply}");
}

#[tokio::test]
async fn a_payment_refusal_permits_a_retry_but_a_paid_response_does_not() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Declined).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    assert!(
        !request(&s, &l, SESSION, "")
            .await
            .contains("fixture-result")
    );
    assert!(wallet.read().unwrap().pending.is_none());
    assert!(
        request(&s, &l, SESSION, "")
            .await
            .contains("fixture-result")
    );
    assert!(request(&s, &l, SESSION, "").await.contains(DUPLICATE));
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    assert_eq!(wallet.read().unwrap().spent.precise(), "$0.003000000");
}

#[tokio::test]
async fn conditional_debits_and_interrupted_stream_recovery() {
    for mode in [
        Outcome::Interrupted,
        Outcome::Declined,
        Outcome::Unavailable,
        Outcome::WrongModel,
    ] {
        let root = tempfile::tempdir().unwrap();
        let wallet = ledger(root.path());
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
        let reply = request(&s, &l, SESSION, "").await;
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 1, "{reply}");
        let state = wallet.read().unwrap();
        assert_eq!(state.spent, Usd::ZERO);
        if matches!(mode, Outcome::Interrupted | Outcome::Unavailable) {
            check_review_before_checkout(&wallet, &fixture).await;
            assert!(reply.contains(PENDING), "{reply}");
            let second = request(&s, &l, SESSION, "").await;
            if matches!(mode, Outcome::Interrupted) {
                // Auto-reconciliation settles the interrupted receipt, then the
                // duplicate guard still stops re-sending the identical prompt.
                assert!(second.contains(DUPLICATE), "{second}");
            } else {
                assert!(second.contains(PENDING), "{second}");
            }
            assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
        }
        let account = super::super::Account {
            wallet: wallet.clone(),
            router: Router::Fixture(fixture.host),
        };
        let login = Login::new(ID, GRANT.as_bytes()).unwrap();
        match mode {
            Outcome::Declined => assert!(state.pending.is_none()),
            Outcome::Interrupted => {
                assert_eq!(
                    state.pending.unwrap().generation.as_deref(),
                    Some("gen-fixture-0")
                );
                account.status(&login).await.unwrap();
                account.status(&login).await.unwrap();
                assert_eq!(wallet.read().unwrap().spent.precise(), "$0.014000000");
            }
            _ => {
                assert!(state.pending.is_some());
                assert!(!reply.contains("fixture-result"));
                let message = account.status(&login).await.unwrap_err();
                assert!(message.contains("vapor opencode resolve"), "{message}");
                assert!(!message.contains("vapor opencode login"));
                assert!(!message.contains("vapor opencode credits"));
                assert_eq!(wallet.snapshot().unwrap(), state);
                assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
            }
        }
    }
}

#[tokio::test]
async fn interrupted_stream_auto_reconciles_on_next_prompt_without_wedging_session() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::InterruptedOnce).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;

    let dropped = request_prompt(&s, &l, SESSION, "", "first turn").await;
    assert!(dropped.contains(PENDING), "{dropped}");
    assert_eq!(
        wallet
            .read()
            .unwrap()
            .pending
            .unwrap()
            .generation
            .as_deref(),
        Some("gen-fixture-0")
    );

    // A new prompt settles gen-fixture-0 ($0.014) automatically and proceeds.
    let recovered = request_prompt(&s, &l, SESSION, "", "continue after glitch").await;
    assert!(
        recovered.contains("fixture-result")
            && recovered.contains("[DONE]")
            && !recovered.contains("\"error\""),
        "{recovered}"
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
    let final_state = wallet.read().unwrap();
    assert!(final_state.pending.is_none());
    assert_eq!(final_state.spent.precise(), "$0.017000000");
}

#[tokio::test]
async fn completed_stream_without_inline_usage_settles_via_generation_receipt() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::CompleteWithoutInlineUsage).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert!(
        reply.contains("fixture-result")
            && reply.contains("[DONE]")
            && !reply.contains("\"error\""),
        "{reply}"
    );
    let state = wallet.read().unwrap();
    assert!(state.pending.is_none());
    assert_eq!(state.spent.precise(), "$0.014000000");
}

#[tokio::test]
async fn completed_stream_closing_before_done_still_settles_and_finishes() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::CompleteWithoutDone).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert!(
        reply.contains("fixture-result")
            && reply.contains("[DONE]")
            && !reply.contains("\"error\""),
        "{reply}"
    );
    let state = wallet.read().unwrap();
    assert!(state.pending.is_none());
    assert_eq!(state.spent.precise(), "$0.003000000");
}

fn listed(catalog: &Catalog, filter: &SearchFilter) -> Result<String, &'static str> {
    let mut output = Vec::new();
    let result = super::super::account::print_models(
        catalog,
        &SearchSignals::default(),
        filter,
        &mut output,
    );
    assert!(result.is_ok() || output.is_empty());
    result.map(|()| String::from_utf8(output).unwrap())
}

#[test]
fn model_search_lists_only_openrouter_capabilities_that_it_understands() {
    let mut data = models();
    data["data"][0]["reasoning"] = json!({
        "supported_efforts": ["high", "low", "low", "ultra", "persistent", "\u{1b}unsafe"],
        "persistent": true
    });
    let catalog = Catalog::parse(&data).unwrap();
    let filter = SearchFilter {
        query: Some("effort:high persistent".into()),
        unrestricted: true,
        zdr_only: false,
        ..Default::default()
    };
    let text = listed(&catalog, &filter).unwrap();
    assert!(
        text.contains("OpenRouter effort low/high · OpenRouter persistent"),
        "{text}"
    );
    assert!(!text.contains("unsafe") && !text.contains("ultra"));
    let empty = SearchFilter {
        query: Some("effort:ultra".into()),
        ..filter
    };
    let none = listed(&catalog, &empty).unwrap();
    assert!(
        none.contains("0 matches") && none.contains("bound the cost"),
        "{none}"
    );
    assert!(!none.contains("--model ID"));

    // [prompt.models] The prompt uses the same terms and keeps the retention filter.
    use vapor_home::openrouter::Catalog as _;
    let screen = |catalog| crate::command::opencode::account::Models {
        catalog,
        signals: SearchSignals::default(),
    };
    let query = "effort:high persistent";
    assert!(
        screen(catalog.clone())
            .search(query, true)
            .models
            .is_empty()
    );
    let zdr = ZdrDirectory::parse(&zdr_listing()).unwrap();
    let ready = screen(catalog.apply_zdr(&zdr, true));
    let matches = ready.search(query, true);
    assert_eq!(matches.models.len(), 1);
    assert_eq!(matches.models[0].id.as_str(), MODEL);
    assert!(ready.search("effort:max", true).models.is_empty());
}

#[test]
fn an_unreviewed_release_can_be_searched_and_listed() {
    let mut data = models();
    data["data"][0]["canonical_slug"] = json!("mistralai/unreviewed");
    let raw = Catalog::parse(&data).unwrap();
    let zdr = ZdrDirectory::parse(&zdr_listing()).unwrap();
    let catalog = raw.apply_zdr(&zdr, true);
    assert!(catalog.reviewed().next().is_none());
    assert!(catalog.affordable(MODEL, Usd::MAX).is_some());
    assert_eq!(catalog.review(MODEL), Review::Supervised);

    let default_filter = SearchFilter::default();
    let error = listed(&catalog, &default_filter).unwrap_err();
    assert!(error.contains("vapor opencode models --all"), "{error}");

    let all_filter = SearchFilter {
        unrestricted: true,
        ..SearchFilter::default()
    };
    let pins = listed(&catalog, &all_filter).unwrap();
    assert!(pins.contains(MODEL), "{pins}");
    assert!(pins.contains("ZDR"), "{pins}");
    assert!(pins.contains("$0.0151552"), "{pins}");
    assert!(!pins.contains("unreviewed"));
    for filter in [default_filter, all_filter] {
        let empty = listed(&Catalog::default(), &filter).unwrap_err();
        assert!(empty.contains("No eligible OpenRouter models"));
        assert!(!empty.contains("--all"));
    }
}

#[test]
fn pin_list_excludes_invalid_and_duplicate_entries_and_supports_search() {
    let mut data = models();
    for id in [
        "lab/duplicate",
        "lab/duplicate",
        "lab/private\n",
        "lab/closed",
        "lab/new",
    ] {
        let mut entry = data["data"][0].clone();
        entry["id"] = json!(id);
        entry["name"] = json!(id);
        entry["canonical_slug"] = json!("lab/revision");
        entry["is_open_weight"] = json!(id != "lab/closed");
        data["data"].as_array_mut().unwrap().push(entry);
    }
    let mut zdr_val = zdr_listing();
    for id in ["lab/closed", "lab/new"] {
        zdr_val["data"].as_array_mut().unwrap().push(json!({
            "model_id": id,
            "tag": format!("{id}/zdr"),
            "status": 0,
            "safety_retention": false,
            "context_length": 131072,
            "max_completion_tokens": 4096,
            "supported_parameters": ["tools", "max_tokens"],
            "pricing": {"prompt": "0.0000001", "completion": "0.0000005", "discount": 0}
        }));
    }
    let catalog = Catalog::parse(&data)
        .unwrap()
        .apply_zdr(&ZdrDirectory::parse(&zdr_val).unwrap(), true);
    let suggested = listed(&catalog, &SearchFilter::default()).unwrap();
    assert!(suggested.contains(MODEL), "{suggested}");
    assert!(!suggested.contains("lab/new"), "{suggested}");

    let all = listed(
        &catalog,
        &SearchFilter {
            unrestricted: true,
            ..SearchFilter::default()
        },
    )
    .unwrap();
    assert!(all.contains("lab/new"), "{all}");
    assert!(all.contains("lab/closed"), "{all}");
    assert!(all.contains(MODEL), "{all}");
    assert_eq!(all.matches("lab/").count(), 2);
    assert!(!all.contains("revision"));

    // [prompt.models] The screen uses the CLI's filters, including the ZDR
    // requirement when the person asks to see all matches.
    use vapor_home::openrouter::Catalog as _;
    let screen = crate::command::opencode::account::Models {
        catalog: catalog.clone(),
        signals: SearchSignals::default(),
    };
    let filtered = screen.search("lab/", false);
    assert_eq!(filtered.hidden, 2);
    assert!(filtered.models.is_empty());
    let all = screen.search("LAB/ NEW", true);
    assert_eq!(all.models.len(), 1);
    assert_eq!(all.models[0].id.as_str(), "lab/new");
    assert!(all.models[0].price.ends_with("/M"));
    assert!(screen.search("duplicate", true).models.is_empty());

    let ow_only = listed(
        &catalog,
        &SearchFilter {
            unrestricted: true,
            open_weight_only: true,
            ..SearchFilter::default()
        },
    )
    .unwrap();
    assert!(ow_only.contains("lab/new"), "{ow_only}");
    assert!(!ow_only.contains("lab/closed"), "{ow_only}");
}

#[tokio::test]
async fn the_interactive_picker_supports_curated_picks_and_live_openrouter_search() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let mut data = models();
    for (id, slug) in [
        ("moonshotai/kimi-k3", "moonshotai/unreviewed"),
        ("lab/new", "lab/new-1"),
    ] {
        let mut entry = data["data"][0].clone();
        entry["id"] = json!(id);
        entry["name"] = json!(id);
        entry["canonical_slug"] = json!(slug);
        data["data"].as_array_mut().unwrap().push(entry);
    }
    let mut zdr_val = zdr_listing();
    for id in ["moonshotai/kimi-k3", "lab/new"] {
        for i in 0..3 {
            zdr_val["data"].as_array_mut().unwrap().push(json!({
                "model_id": id,
                "tag": format!("{id}/host-{i}"),
                "status": 0,
                "safety_retention": false,
                "context_length": 131072,
                "max_completion_tokens": 4096,
                "supported_parameters": ["tools", "max_tokens"],
                "pricing": {"prompt": "0.0000001", "completion": "0.0000005", "discount": 0}
            }));
        }
    }
    let catalog = Catalog::parse(&data)
        .unwrap()
        .apply_zdr(&ZdrDirectory::parse(&zdr_val).unwrap(), true);
    let signals = SearchSignals::default();
    for (answers, expected) in [
        (vec!["0", ""], None),
        (vec!["1"], Some(MODEL.to_owned())),
        (vec!["lab/new"], Some("lab/new".to_owned())),
        (vec!["new", "1"], Some("lab/new".to_owned())),
        (vec!["kimi", "*", "/", "1"], Some(MODEL.to_owned())),
    ] {
        let mut keys = answers.into_iter();
        let selected = super::super::account::choose_model(&catalog, &signals, true, |_| {
            Ok(keys.next().unwrap().into())
        })
        .unwrap();
        assert_eq!(selected, expected);
    }
    for offer in catalog.offers() {
        let mut cloud = fixture.cloud(wallet.clone());
        cloud.model = offer.id.clone();
        cloud.catalog = catalog.clone();
        let review = Target::Cloud(cloud).review();
        assert_eq!(review, Review::Supervised);
        assert!(
            review
                .permissions()
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["effect"] != "allow")
        );
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn openrouter_search_reads_the_catalog_without_starting_or_spending() {
    use vapor_home::openrouter::Catalog as _;
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let before = wallet.read().unwrap();
    for (mode, count) in [(Outcome::Complete, 1), (Outcome::NoZdr, 0)] {
        let fixture = Fixture::serve(wallet.clone(), mode).await;
        let account = super::super::Account {
            wallet: wallet.clone(),
            router: Router::Fixture(fixture.host),
        };
        let login = Login::new(ID, GRANT.as_bytes()).unwrap();
        let models = account.models(&login, true).await.unwrap();
        for all in [false, true] {
            assert_eq!(models.search("MiStral flash", all).models.len(), count);
        }
        assert_eq!(wallet.read().unwrap(), before);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    }
}

// [prompt.choice] The local screen has the same prices and permissions as
// the pane, and checking them never reserves a request.
#[tokio::test]
async fn openrouter_reviews_the_exact_offer_without_spending() {
    use super::super::{Account, launch};
    use vapor_home::openrouter::launch::Selection;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let selection = Selection {
        model: MODEL.to_owned().try_into().unwrap(),
        folder: folder.to_str().unwrap().into(),
    };
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let account = Account {
        wallet: wallet.clone(),
        router: Router::Fixture(fixture.host),
    };
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    let before = wallet.snapshot().unwrap();
    let offers = launch::Offers::load(&account, &login, true).await.unwrap();
    let policy = SessionPolicy::default();
    let quote = offers.quote(&selection, &before, policy).unwrap();
    assert_eq!(quote.review.model, selection.model);
    assert_eq!(quote.weekly_left.as_deref(), Some("$1.00"));
    assert_eq!(
        quote.review.permissions,
        vapor_proto::session_approval::PermissionMode::Auto
    );
    assert!(quote.strict_zdr && quote.review.continue_turns);
    assert_eq!(quote.steps, 24);
    assert_eq!(quote.input_per_million, "$0.1");
    assert_eq!(quote.output_per_million, "$0.5");
    let offer = offers.catalog.get(MODEL).unwrap();
    assert_eq!(quote.hold, offer.maximum.compact());
    let different = |offers: &launch::Offers, state: &Ledger, policy| {
        let other = offers.quote(&selection, state, policy).unwrap();
        assert_ne!(quote.review, other.review);
    };
    different(
        &offers,
        &before,
        SessionPolicy {
            automation: Automation::MANUAL,
            ..policy
        },
    );
    let mut state = before.clone();
    state.connection = Some("a".repeat(32));
    different(&offers, &state, policy);
    state = before.clone();
    state.limit = None;
    different(&offers, &state, policy);
    let changed = Fixture::serve(wallet.clone(), Outcome::Changed).await;
    let other = Account {
        wallet: wallet.clone(),
        router: Router::Fixture(changed.host),
    };
    let updated = launch::Offers::load(&other, &login, true).await.unwrap();
    different(&updated, &before, policy);
    let mut changed = launch::Offers::load(&account, &login, true).await.unwrap();
    for (field, value) in [
        (
            "pricing",
            json!({"prompt":"0.0000002","completion":"0.0000005","discount":0}),
        ),
        ("safety_retention", json!(true)),
    ] {
        let mut listing = zdr_listing();
        let last = listing["data"].as_array_mut().unwrap().last_mut().unwrap();
        last[field] = value;
        changed.catalog = Catalog::parse(&models())
            .unwrap()
            .apply_zdr(&ZdrDirectory::parse(&listing).unwrap(), true);
        different(&changed, &before, policy);
    }
    let mut tight = before.clone();
    tight.limit = Usd::budget("0.01");
    assert!(
        offers
            .quote(&selection, &tight, policy)
            .unwrap_err()
            .contains("allowance")
    );
    std::fs::rename(&folder, root.path().join("old")).unwrap();
    std::fs::create_dir(&folder).unwrap();
    different(&offers, &before, policy);
    assert_eq!(wallet.snapshot().unwrap(), before);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
}

// [prompt.start] Looking up an old charge and settling an estimate are
// separate from the next start. A stale answer cannot close a newer hold.
#[tokio::test]
async fn openrouter_reconciles_known_receipts_and_requires_each_other_decision() {
    use super::super::{Account, launch};
    use vapor_home::openrouter::launch::{Charge, Preview};
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let account = Account {
        wallet: wallet.clone(),
        router: Router::Fixture(fixture.host),
    };
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    let amount = Usd::budget("0.10").unwrap();
    let reserve = || {
        wallet
            .update(|state| state.reserve(ID, MODEL, amount, amount, Usd::ZERO, now()?))
            .unwrap()
    };
    let first = reserve();
    let active = wallet.exclusive().unwrap();
    assert_eq!(
        launch::blocker(&account, &login, None).await.unwrap(),
        Some(Preview::Busy)
    );
    drop(active);
    let missing = || async {
        let Some(Preview::Resolve {
            charge: Charge::MissingReceipt { hold, .. },
            revision,
        }) = launch::blocker(&account, &login, None).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(hold, "$0.10");
        revision
    };
    let stale = missing().await;
    assert_eq!(wallet.snapshot().unwrap().spent, Usd::ZERO);
    wallet
        .update(|state| {
            state.hold(first)?.generation = Some("gen-fixture-0".into());
            Ok(())
        })
        .unwrap();
    assert_eq!(launch::blocker(&account, &login, None).await.unwrap(), None);
    let recovered = wallet.snapshot().unwrap().last.unwrap();
    assert!(!recovered.estimated);
    assert_eq!(recovered.charge.compact(), "$0.014");
    let second = reserve();
    assert!(
        launch::blocker(&account, &login, Some(stale))
            .await
            .is_err()
    );
    assert_eq!(wallet.snapshot().unwrap().pending.unwrap().number, second);
    let current = missing().await;
    assert_eq!(
        launch::blocker(&account, &login, Some(current))
            .await
            .unwrap(),
        None
    );
    assert!(wallet.snapshot().unwrap().last.unwrap().estimated);
    let third = reserve();
    wallet
        .update(|state| state.settle(third, amount.times(2).unwrap(), false))
        .unwrap();
    let Some(Preview::Resolve {
        charge: Charge::Overrun { .. },
        revision,
    }) = launch::blocker(&account, &login, None).await.unwrap()
    else {
        panic!()
    };
    assert!(wallet.snapshot().unwrap().paused);
    assert!(
        launch::blocker(&account, &login, Some(current))
            .await
            .is_err()
    );
    assert_eq!(
        launch::blocker(&account, &login, Some(revision))
            .await
            .unwrap(),
        None
    );
    assert!(!wallet.snapshot().unwrap().paused);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn exchange_and_launch_keep_the_upstream_grant_out_of_the_environment() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let router = Router::Fixture(fixture.host);
    let login = router
        .exchange(zeroize::Zeroizing::new(b"{}".to_vec()), ID)
        .await
        .unwrap();
    assert_eq!(login.id(), ID);
    assert_eq!(login.bearer(), GRANT.as_bytes());
    let target = Target::Cloud(fixture.cloud(wallet.clone()));
    let mut profile = Profile {
        binary: "opencode".into(),
        root: root.path().join("managed"),
        conversation: Some(crate::command::opencode::Conversation {
            resumed: false,
            mission: false,
            id: "ses_12345678901234567890123456".into(),
            prompt: Some("--help me".into()),
        }),
    };
    let command = profile.launch(&target, fixture.host, SESSION, Automation::default());
    let prompted = [
        "--standalone",
        "--auto",
        "--session=ses_12345678901234567890123456",
        "--prompt=--help me",
    ];
    assert_eq!(command.get_args().collect::<Vec<_>>(), prompted);
    profile.conversation.as_mut().unwrap().prompt = None;
    let resumed = profile.launch(&target, fixture.host, SESSION, Automation::default());
    assert_eq!(resumed.get_args().collect::<Vec<_>>(), &prompted[..3]);
    profile.conversation = None;
    let command = profile.launch(&target, fixture.host, SESSION, Automation::default());
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["--standalone", "--auto"]
    );
    let env = command
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
    assert_eq!(
        std::path::Path::new(env["XDG_DATA_HOME"]),
        profile.root.join("openrouter").join(ID).join("data")
    );
    assert_eq!(env["VAPOR_OPENCODE_CHILD"], "1");
    assert!(!env.contains_key("OPENROUTER_API_KEY"));
    assert!(!env.values().any(|v| v.contains(GRANT)));
    let cfg: Value = serde_json::from_str(env["OPENCODE_CONFIG_CONTENT"]).unwrap();
    assert_eq!(cfg["model"], format!("openrouter/{MODEL}"));
    assert_eq!(cfg["agents"]["build"]["model"], cfg["model"]);
    for name in ["title", "summary", "general", "explore"] {
        assert_eq!(cfg["agents"][name]["disabled"], true);
    }
    assert_eq!(cfg["compaction"]["auto"], true);
    assert_eq!(cfg["compaction"]["background"], false);
    assert_eq!(cfg["agents"]["build"]["steps"], 24);
    assert_eq!(
        cfg["provider"]["openrouter"]["models"][MODEL]["limit"]["context"],
        131_072
    );
    assert_eq!(
        cfg["provider"]["openrouter"]["models"][MODEL]["limit"]["output"],
        4_096
    );
    assert_eq!(cfg["provider"]["openrouter"]["options"]["apiKey"], SESSION);
    assert!(
        cfg["policies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["action"] == "experimental.tool.auto" && p["effect"] == "allow")
    );
    for name in ["experimental.permission.save", "plugin.use", "mcp.use"] {
        assert!(
            cfg["policies"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["action"] == name && p["effect"] == "deny")
        );
    }
    assert_eq!(cfg["permissions"][0]["effect"], "deny");
    assert!(
        cfg["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["action"] == "question" && p["effect"] == "ask")
    );
    assert!(
        cfg["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["action"] == "edit" && p["effect"] == "allow")
    );

    // Manual mode omits --auto, disables auto-compaction, and requires approval per tool.
    let manual = profile.launch(&target, fixture.host, SESSION, Automation::MANUAL);
    assert_eq!(manual.get_args().collect::<Vec<_>>(), ["--standalone"]);
    let manual_env = manual
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?, v?.to_str()?)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let manual_cfg: Value = serde_json::from_str(manual_env["OPENCODE_CONFIG_CONTENT"]).unwrap();
    assert_eq!(manual_cfg["compaction"]["auto"], false);
    assert_eq!(manual_cfg["compaction"]["background"], false);
    assert_eq!(manual_cfg["agents"]["build"]["steps"], 8);
    assert!(
        manual_cfg["policies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["action"] == "experimental.tool.auto" && p["effect"] == "deny")
    );
    assert!(
        manual_cfg["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["effect"] != "allow")
    );
    wallet
        .update(|l| {
            l.connection = None;
            Ok(())
        })
        .unwrap();
    let (s, l) = session(target).await;
    assert!(
        request(&s, &l, SESSION, "")
            .await
            .contains("sign-in changed")
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
}

// scripts/opencode-onboarding.py supplies a private home, PATH with the
// pinned executable, terminal input, and assertions on the synthetic receipt.
// The production executable has no fixture mode or override for OpenRouter.
#[tokio::test]
#[ignore = "Needs the pinned OpenCode executable and the onboarding PTY driver"]
async fn standalone_openrouter() {
    use std::io::IsTerminal as _;
    assert!(std::io::stdin().is_terminal());
    let root = std::path::PathBuf::from(std::env::var_os("VAPOR_TEST_OPENCODE_ROOT").unwrap());
    std::fs::create_dir(&root).unwrap();
    // Verify and stage before the menu, so the test never invokes the installer.
    super::super::install::release()
        .unwrap()
        .find(&root, &std::env::var_os("PATH").unwrap())
        .unwrap()
        .unwrap();
    let wallet = ledger(&root);
    // [prompt.models] Exercise the production server, broker, and terminal together.
    // A declined list, two requests in one conversation, then a resume with
    // only the original model. The resume must not send a third request.
    if std::env::var_os("VAPOR_TEST_OPENCODE_PICKER").is_some() {
        let fixture = Fixture::serve(wallet.clone(), Outcome::Picker).await;
        let account = super::super::Account {
            wallet: wallet.clone(),
            router: Router::Fixture(fixture.host),
        };
        for (attempt, resumed) in [false, false, true].into_iter().enumerate() {
            let conversation = super::super::Conversation {
                id: "ses_abcdefghijklmnopqrstuvwxyz".into(),
                resumed,
                mission: false,
                prompt: (!resumed).then(|| "First".into()),
            };
            let running = super::super::start_cloud(
                &root,
                &account,
                Login::new(ID, GRANT.as_bytes()).unwrap(),
                Some(MODEL.into()),
                Some(conversation),
                SessionPolicy::default(),
                true,
                false,
            )
            .await
            .unwrap();
            if attempt == 0 {
                assert!(running.is_none());
                assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
                continue;
            }
            let mut updates = running.as_ref().unwrap().selections();
            assert_eq!(super::super::finish(running).await.unwrap(), 0);
            assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
            assert_eq!(
                *updates.borrow_and_update(),
                if resumed { MODEL } else { SECOND }
            );
            assert_eq!(wallet.read().unwrap().last.unwrap().model, SECOND);
        }
        return;
    }
    let fixture = Fixture::serve(wallet.clone(), Outcome::Complete).await;
    let account = super::super::Account {
        wallet: wallet.clone(),
        router: Router::Fixture(fixture.host),
    };
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    // List the account's exact IDs, then decline a named model. Neither
    // inspecting the catalog nor previewing a model reserves a request.
    let original = wallet.read().unwrap();
    let catalog = account.router.catalog(&login, true).await.unwrap();
    assert!(
        listed(&catalog, &SearchFilter::default())
            .unwrap()
            .contains(MODEL)
    );
    super::super::account::print_models(
        &catalog,
        &SearchSignals::default(),
        &SearchFilter {
            unrestricted: true,
            ..SearchFilter::default()
        },
        &mut std::io::stdout().lock(),
    )
    .unwrap();
    assert!(
        super::super::start_cloud(
            &root,
            &account,
            Login::new(ID, GRANT.as_bytes()).unwrap(),
            Some(MODEL.into()),
            None,
            SessionPolicy::default(),
            true,
            false,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(wallet.read().unwrap(), original);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    // The interactive picker cancels cleanly without making paid calls.
    fixture.credits.store(10, Ordering::SeqCst);
    assert!(
        super::super::start_cloud(
            &root,
            &account,
            Login::new(ID, GRANT.as_bytes()).unwrap(),
            None,
            None,
            SessionPolicy::default(),
            true,
            false,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    let mut attempts = 0;
    let open = || {
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
        attempts += 1;
        // Closing the first checkout changes nothing. Only the second
        // updates the provider, and neither one starts a paid session.
        if attempts == 2 {
            fixture.credits.store(10, Ordering::SeqCst);
        }
        Ok(())
    };
    timeout(Duration::from_secs(120), async {
        // As in task::by_hand, the conversation exists before the person types.
        // Without an ID this would exercise --standalone and skip server readiness.
        let conversation = super::super::Conversation {
            id: "ses_abcdefghijklmnopqrstuvwxyz".into(),
            resumed: false,
            mission: false,
            prompt: None,
        };
        let running = super::super::connected(
            &root,
            &account,
            login,
            Some(conversation),
            SessionPolicy::default(),
            true,
            false,
            open,
        )
        .await?;
        super::super::finish(running).await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    let final_state = wallet.read().unwrap();
    assert!(final_state.pending.is_none());
    assert_eq!(final_state.spent.precise(), "$0.003000000");

    // [prompt.choice] [prompt.start] Home reviewed the price and folder.
    // The driver supplies no input to the second pane before its first reply.
    use super::super::{launch, task};
    use vapor_home::openrouter::launch::Selection;
    use vapor_providers::{host_identity, mission_receipts};
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    let selection = Selection {
        folder: std::env::current_dir().unwrap().to_str().unwrap().into(),
        model: MODEL.to_owned().try_into().unwrap(),
    };
    let offers = launch::Offers::load(&account, &login, true).await.unwrap();
    let restricted = json!({"permissions": "off", "retries": false});
    let (quote, _) =
        launch::current(&offers, &account, &login, &selection, Some(&restricted)).unwrap();
    let now = now().unwrap();
    let home = root.join("fixture-home");
    std::fs::create_dir(&home).unwrap();
    let task: vapor_proto::TaskRecord = serde_json::from_value(json!({
        "id":ID, "prompt":"Show the project folder", "title":"", "provider":"claude",
        "cwd":selection.folder, "project":"fixture", "rex_session":"", "state":"launching",
        "host_id":host_identity::load_or_create_host_id(&home).unwrap(),
        "headline":"", "created_at_secs":now, "updated_at_secs":now,
        "facets":{"vapor.choice":{"family":"openrouter","release":MODEL}, (vapor_providers::session_options::FACET): restricted}
    }))
    .unwrap();
    mission_receipts::prepare_openrouter(&home, &task, &quote.review).unwrap();
    let claim = mission_receipts::claim_opencode(&home, ID, Some(ID), std::process::id())
        .unwrap()
        .unwrap();
    let running = launch::start_with(
        &home,
        &task,
        &claim,
        task::conversation(&task).unwrap(),
        account,
        login,
    )
    .await
    .unwrap();
    // A Home quote authorizes only its reviewed model.
    assert_eq!(
        running
            .session
            .target
            .discovery(&Method::GET, "/api/v1/models/user")
            .unwrap()["data"],
        json!([{"id": MODEL}])
    );
    assert_eq!(super::super::finish(Some(running)).await.unwrap(), 0);
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn done_without_finish_reason_does_not_settle_or_emit_done() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::DoneWithoutFinish).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert!(reply.contains("fixture-result"), "{reply}");
    assert!(reply.contains("\"error\""), "{reply}");
    assert!(reply.contains(PENDING), "{reply}");
    let state = wallet.read().unwrap();
    assert_eq!(state.spent, Usd::ZERO);
    let held = state.pending.expect("pending hold");
    assert_eq!(held.generation.as_deref(), Some("gen-fixture-0"));
}

#[tokio::test]
async fn no_zdr_opt_out_omits_zdr_routing_and_allows_non_zdr_models() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::NoZdr).await;
    let router = Router::Fixture(fixture.host);
    let login = Login::new(ID, GRANT.as_bytes()).unwrap();
    // With ZDR on (default), a model without ZDR endpoints is absent from active catalog
    // while present in raw catalog.
    let (active_zdr, raw) = router.catalog_with_raw(&login, true).await.unwrap();
    assert!(active_zdr.get(MODEL).is_none());
    assert!(raw.get(MODEL).is_some());
    // With --no-zdr (zdr=false), the model runs without provider.zdr.
    let non_zdr = router.catalog(&login, false).await.unwrap();
    assert!(non_zdr.get(MODEL).is_some());
    let cloud = Cloud {
        wallet: wallet.clone(),
        router,
        login,
        catalog: non_zdr,
        model: MODEL.into(),
        switches: Vec::new(),
        zdr: false,
    };
    let (s, l) = session(Target::Cloud(cloud)).await;
    let reply = request(&s, &l, SESSION, "").await;
    assert!(
        reply.contains("fixture-result") && reply.contains("[DONE]"),
        "{reply}"
    );
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn zdr_disappearing_mid_session_blocks_the_next_turn_before_spending() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::ZdrDropped).await;
    let (s, l) = session(Target::Cloud(fixture.cloud(wallet.clone()))).await;
    let first = request(&s, &l, SESSION, "").await;
    assert!(first.contains("fixture-result"), "{first}");
    let second = request(&s, &l, SESSION, "").await;
    assert!(second.contains("prices changed"), "{second}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn non_curated_openrouter_models_require_manual_review_unless_auto_is_explicit() {
    let curated = catalog().get(MODEL).unwrap().clone();
    let mut uncurated = curated.clone();
    uncurated.id = "lab/other".into();
    uncurated.canonical = "lab/other-1".into();

    let default = SessionPolicy::default();
    assert!(
        super::super::effective_cloud_policy(default, &curated, false)
            .automation
            .auto_approve
    );
    let restricted = super::super::effective_cloud_policy(default, &uncurated, false);
    assert!(!restricted.automation.auto_approve);
    assert_eq!(
        restricted.approval_mode,
        crate::approvals::ApprovalMode::Off
    );
    let explicit = super::super::effective_cloud_policy(default, &uncurated, true);
    assert!(explicit.automation.auto_approve);
}

// [prompt.models] A suggestion names one release and does not turn on automatic approval.
#[test]
fn glimmer_suggestion_is_pinned_and_keeps_interactive_review() {
    let mut offer = catalog().get(MODEL).unwrap().clone();
    offer.id = "meta/muse-glimmer-1.5".into();
    offer.canonical = "meta/muse-glimmer-1.5-20261218".into();
    assert_eq!(offer.reviewed().unwrap().name, "Muse Glimmer 1.5");
    let default = SessionPolicy::default();
    assert!(
        !super::super::effective_cloud_policy(default, &offer, false)
            .automation
            .auto_approve
    );
    offer.canonical.push_str("-different");
    assert!(offer.reviewed().is_none());
}

// [prompt.models] The native picker, discovery, routing, and receipts
// must agree about the model, even after switching back.
#[tokio::test]
async fn opencode_picker_switches_within_the_reviewed_models() {
    let root = tempfile::tempdir().unwrap();
    let wallet = ledger(root.path());
    let fixture = Fixture::serve(wallet.clone(), Outcome::Picker).await;
    let mut cloud = fixture.cloud(wallet.clone());
    cloud.catalog = cloud.router.catalog(&cloud.login, true).await.unwrap();
    let mut pinned = fixture.cloud(wallet.clone());
    pinned.catalog = cloud.catalog.clone();
    let pinned = Target::Cloud(pinned);
    assert_eq!(
        pinned
            .discovery(&Method::GET, "/api/v1/models/user")
            .unwrap()["data"],
        json!([{"id":MODEL}])
    );
    let (one, listener) = session(pinned).await;
    assert!(
        !request_model(&one, &listener, SESSION, "", "Not approved", SECOND)
            .await
            .contains("[DONE]")
    );
    assert!(wallet.read().unwrap().pending.is_none());

    let first = cloud.catalog.get(MODEL).unwrap();
    let policy = SessionPolicy::default();
    let choices =
        super::super::models::alternatives(&cloud.catalog, first, Usd::MAX, policy, false);
    assert_eq!(choices.len(), 1);
    assert!(
        super::super::models::alternatives(&cloud.catalog, first, Usd::ZERO, policy, false)
            .is_empty()
    );
    cloud.switches = choices.iter().map(|o| o.id.clone()).collect();
    let target = Target::Cloud(cloud);
    let listing = target
        .discovery(&Method::GET, "/api/v1/models/user")
        .unwrap();
    let ids = listing["data"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    let profile = Profile {
        binary: "opencode".into(),
        root: root.path().join("managed"),
        conversation: None,
    };
    let cmd = profile.configured(&target, fixture.host, SESSION, Automation::default());
    let cfg = cmd
        .get_envs()
        .find(|(k, _)| *k == "OPENCODE_CONFIG_CONTENT")
        .unwrap()
        .1
        .unwrap();
    let cfg: Value = serde_json::from_str(cfg.to_str().unwrap()).unwrap();
    assert_eq!(cfg["model"], format!("openrouter/{MODEL}"));
    assert_eq!(cfg["agents"]["build"]["model"], cfg["model"]);
    let models = &cfg["provider"]["openrouter"]["models"];
    assert_eq!(models.as_object().unwrap().len(), 2);
    for m in ids {
        assert_eq!(models[m["id"].as_str().unwrap()]["limit"]["output"], 4096);
    }
    let (s, l) = session(target).await;
    let send = |model, text| request_model(&s, &l, SESSION, "", text, model);
    assert!(!send("other/model", "Unlisted").await.contains("[DONE]"));
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    for (model, text) in [(MODEL, "One"), (SECOND, "Two"), (MODEL, "Three")] {
        let reply = send(model, text).await;
        assert!(reply.contains("[DONE]") && reply.contains(model), "{reply}");
        assert_eq!(wallet.read().unwrap().last.unwrap().model, model);
        assert_eq!(*s.selected.borrow(), model);
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 3);
    assert!(wallet.read().unwrap().pending.is_none());
}
