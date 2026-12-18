// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::{http, relay::cloud_config_path};
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::Value;
use tower::ServiceExt;
use vapor_proto::{
    AccountRecord, HostId, Lease, ModelTier, ProviderKind, SessionId,
    session_approval::PermissionMode,
};

pub(super) const PERSON: &str = "fixture-person";
const INSTANCE: &str = "11111111111111111111111111111111";

pub(super) struct Host {
    pub(super) state: DaemonState,
    router: axum::Router,
    pub(super) subject: Subject,
    wrapper: String,
    task: TaskRecord,
    poll: u64,
    _home: tempfile::TempDir,
}

impl Host {
    pub(super) async fn new(port: u16) -> Self {
        assert!(port >= 1024);
        let home = tempfile::tempdir().unwrap();
        let path = cloud_config_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path,json!({"relay_url":format!("http://127.0.0.1:{port}"),"token":"host-token","host_id":"mac1","device_id":"host-token"}).to_string()).unwrap();
        let pid = std::process::id();
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.path().to_owned())
            .with_host_id(HostId("mac1".into()));
        state.set_local_token(PERSON.into());
        let now = DaemonState::now_secs();
        let account: AccountRecord = serde_json::from_value(json!({
            "id":"codex:test","provider":"codex","label":"Fixture","readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
            "usage":{"observed_at_secs":now,"groups":[],"earned_reset_available":false}
        }))
        .unwrap();
        state.ledger().write().await.upsert_account(account.clone());
        let session_id = SessionId("wrapper".into());
        state.ledger().write().await.restore_leases(
            vec![Lease {
                token: LeaseToken(1),
                session_id: session_id.clone(),
                host_id: state.host_id().clone(),
                account_id: account.id.clone(),
                provider: ProviderKind::Codex,
                tier: ModelTier::Standard,
                acquired_at_secs: now,
                expires_at_secs: now + 180,
            }],
            now,
        );
        let db = state.vapor_store().unwrap();
        let mut task:TaskRecord=serde_json::from_value(json!({"id":"task-1700000000-1","host_id":"mac1","title":"Example","prompt":"Example","cwd":"/example","project":"books","rex_session":"example","state":"launching","headline":"Example","provider":"codex","created_at_secs":now-2,"updated_at_secs":now-2})).unwrap();
        db.create_local_session_task("mac1", &task).unwrap();
        task.session_id = Some(session_id);
        task.pid = Some(pid);
        task.account_id = Some(account.id);
        task.state = TaskState::Working;
        task.updated_at_secs = now;
        db.upsert_task(&task).unwrap();
        state.hold_tasks().upsert(task.clone());
        let (wrapper, _) = state.tokens().issue("wrapper", "fixture").unwrap().unwrap();
        let sync = Synchronize {
            session_id: "wrapper".into(),
            instance: INSTANCE.into(),
            sequence: 1,
            applied_revision: None,
            limits: Limits {
                permissions: PermissionMode::Review,
                launch_questions: false,
                transient_retries: false,
            },
        };
        synchronize(&state, Some(Peer::Process(pid)), &sync, true).unwrap();
        let subject = binding(&state, &task).unwrap().0;
        // A host serves every request through one router. Token, grant and
        // delivery checks run against its shared state on each request.
        let mut host = Self {
            router: http::router(state.clone()),
            state,
            wrapper,
            task,
            subject,
            poll: 0,
            _home: home,
        };
        assert_eq!(host.frame(false, 7).await, Value::Null);
        host
    }
    pub(super) async fn call(&self, op: &str, actor: &str, data: Value) -> (StatusCode, Value) {
        let peer = if actor == PERSON {
            1
        } else {
            std::process::id()
        };
        let request = Request::post(format!("/v2/{op}"))
            .extension(ConnectInfo(Peer::Process(peer)))
            .header("host", "127.0.0.1:7845")
            .header("authorization", format!("Bearer {actor}"))
            .header("content-type", "application/json")
            .body(Body::from(data.to_string()))
            .unwrap();
        let reply = self.router.clone().oneshot(request).await.unwrap();
        let code = reply.status();
        let bytes = to_bytes(reply.into_body(), 8192).await.unwrap();
        (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    pub(super) async fn post(&self, op: &str, data: Value) -> Value {
        let (status, result) = self.call(op, PERSON, data).await;
        assert_eq!(status, StatusCode::OK, "{op}");
        result
    }
    pub(super) async fn frame(&mut self, idle: bool, revision: u64) -> Value {
        self.task.state = if idle {
            TaskState::Idle
        } else {
            TaskState::Working
        };
        self.state.hold_tasks().upsert(self.task.clone());
        self.poll += 1;
        let pid = std::process::id();
        let mut data = json!({"session_id":"wrapper","instance":INSTANCE,"idle":idle,"poll":self.poll,"prompt_revision":revision,
            "binding":{"pid":pid,"child_pid":pid,"provider":"codex","payer":"codex:test"}});
        if !idle {
            data["steer_turn"] = json!(format!("{revision:032x}"));
        }
        if !idle && revision == 7 {
            data["steer_turn"] = json!("7".repeat(32));
        }
        let (code, result) = self
            .call("session-input/receive", &self.wrapper, data)
            .await;
        assert_eq!(code, StatusCode::OK);
        result
    }
    pub(super) async fn confirm(&self, delivery: Value, id: &str, text: &str, steering: bool) {
        assert_eq!(delivery["request_id"], id.repeat(32));
        assert_eq!(delivery["text"], text);
        assert_eq!(delivery.get("steer_turn").is_some(), steering);
        let (status, result) = self
            .call(
                "session-input/settle",
                &self.wrapper,
                json!({"request_id":delivery["request_id"],"observation":"submitted"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["phase"], "submitted");
    }
}

#[tokio::test]
async fn a_session_or_its_wrapper_cannot_grant_control() {
    if vapor_os::peer::process_birth(std::process::id()).is_none() {
        return;
    }
    let host = Host::new(34812).await;
    for verb in ["selection", "prepare", "approve", "revoke"] {
        let path = format!("paired-session-input/{verb}");
        let caller = "untrusted";
        assert_ne!(host.call(&path, caller, json!({})).await.0, StatusCode::OK);
        assert_eq!(
            host.call(&path, &host.wrapper, json!({})).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let value = host
        .post(
            "paired-session-input/selection",
            json!({"subject":host.subject,"device_id":"phone-token"}),
        )
        .await;
    assert_eq!(value, json!({"actions":[],"views":[]}));
    let delivery = host.post("session-input/read", json!(host.subject)).await;
    assert_eq!(delivery["steer_turn"], "7".repeat(32));
}

use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::timeout;
use vapor_proto::session_views::{
    PAIRED_AUDIENCE, PAIRED_ISSUER, SessionViewLocator, SessionViewQuery, SessionViewRequest,
    SessionViewResult,
};

fn audience() -> PairedSessionAudience {
    PairedSessionAudience {
        issuer: PAIRED_ISSUER.into(),
        audience: paired::AUDIENCE.into(),
        account_id: "fixture".into(),
        host_id: "mac1".into(),
        host_device_id: "host-token".into(),
        device_id: "phone-token".into(),
    }
}

async fn fixture(
    actions: &[Timing],
    while_shared: bool,
) -> (Host, Locator, Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let available = Arc::new(AtomicBool::new(true));
    let live = available.clone();
    let server = tokio::spawn(async move {
        for index in 0..17 {
            let (mut stream, _) = timeout(Duration::from_secs(8), listener.accept())
                .await
                .unwrap()
                .unwrap();
            timeout(Duration::from_secs(4),async{
                let mut bytes=[0;2048];
                let mut n=0;
                while !bytes[..n].ends_with(b"\r\n\r\n"){
                    let count=stream.read(&mut bytes[n..]).await.unwrap();
                    assert_ne!(count,0);
                    n+=count;
                }
                let request=std::str::from_utf8(&bytes[..n]).unwrap();
                assert!(request.to_ascii_lowercase().contains("authorization: bearer host-token\r\n"));
                let mut who=audience();
                if index==0 {
                    assert!(request.starts_with("GET /api/relay/v2/session-views/recipient?device_id=phone-token HTTP/1.1\r\n"));
                    who.audience=PAIRED_AUDIENCE.into();
                } else {
                    assert!(request.starts_with("GET /api/relay/v2/paired-session-input/recipient?host_id=mac1&device_id=phone-token HTTP/1.1\r\n"));
                }
                if !live.load(Ordering::SeqCst){who.account_id="revoked".into();}
                let body=json!(who).to_string();
                stream.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }).await.unwrap();
        }
    });
    let host = Host::new(port).await;
    let db = host.state.vapor_store().unwrap();
    let reader = PairedSessionAudience {
        audience: PAIRED_AUDIENCE.into(),
        ..audience()
    };
    let create = json!({"host_id":"mac1","project":"books","instance_id":"sessions","device_id":"phone-token"});
    let request = if while_shared {
        json!({"while_shared":create})
    } else {
        create
    };
    let route = "session-views/create-paired";
    assert_eq!(
        host.call(route, &host.wrapper, request.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let view: SessionViewLocator = serde_json::from_value(host.post(route, request).await).unwrap();
    let prep=host.post("session-views/prepare",json!({"host_id":"mac1","grant_id":view.grant_id,"task_id":host.subject.task_id,"mode":"live","name":"Reviewed example"})).await;
    let details = json!({"subject":host.subject,"device_id":"phone-token","view_id":view.grant_id,"row_id":prep["row"]["id"],"actions":actions});
    assert!(
        db.paired_input_row(&host.subject, "phone-token", None, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    host.post(
        "session-views/admit",
        json!({"host_id":"mac1","grant_id":view.grant_id,"receipt":prep["receipt"]}),
    )
    .await;
    let listing = host
        .post(
            "paired-session-input/selection",
            json!({"subject":host.subject}),
        )
        .await;
    assert_eq!(listing["views"][0]["view_id"], view.grant_id);
    assert_eq!(listing["views"][0]["has_other_rows"], false);
    let grant = host.post("paired-session-input/prepare", details).await;
    let loc: Locator = serde_json::from_value(grant["locator"].clone()).unwrap();
    assert!(!loc.matches(&reader));
    assert!(host.remote(&loc, Operation::Read).await.is_err());
    host.post("paired-session-input/approve", json!(loc)).await;
    assert!(host.remote(&loc, Operation::Read).await.is_ok());
    (host, loc, available, server)
}

impl Host {
    async fn remote(&self, loc: &Locator, op: Operation) -> Result<Value, Error> {
        let proof = recipient(&self.state, "phone-token")
            .await
            .ok_or(Error::FORBIDDEN)?;
        let state = self.state.clone();
        let locator = loc.clone();
        let response = crate::blocking::run(move || perform(&state, locator, op, proof))
            .await
            .unwrap()?;
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        Ok(serde_json::from_slice(&body).unwrap())
    }
}

fn queue(id: &str) -> Operation {
    Operation::Send(Submission {
        request_id: id.repeat(32),
        timing: Timing::Queue,
        prompt_revision: 7,
        text: "Phone message.".into(),
        steer_turn: None,
    })
}

#[tokio::test]
async fn pending_turns_refuse_changed_authority_without_blocking_a_local_reply() {
    if vapor_os::peer::process_birth(std::process::id()).is_none() {
        return;
    }
    for case in [
        "revoke",
        "expire",
        "forget",
        "while_shared",
        "replacement",
        "pair",
    ] {
        let (mut host, loc, live, server) = fixture(&[Timing::Queue], case == "while_shared").await;
        let Operation::Send(mut disallowed) = queue("d") else {
            unreachable!()
        };
        disallowed.timing = Timing::Steer;
        disallowed.steer_turn = Some("7".repeat(32));
        assert!(
            host.remote(&loc, Operation::Send(disallowed))
                .await
                .is_err()
        );
        for id in ["a", "b"] {
            assert_eq!(
                host.remote(&loc, queue(id)).await.unwrap()["phase"],
                "queued"
            );
        }
        match case {
            "revoke" => {
                host.post("paired-session-input/revoke", json!(loc)).await;
            }
            "expire" => {
                let mut sessions = host.state.approval_controls().0.lock().unwrap();
                sessions
                    .get_mut("wrapper")
                    .unwrap()
                    .input
                    .as_mut()
                    .unwrap()
                    .phone
                    .as_mut()
                    .unwrap()
                    .expires_at = 1;
            }
            "forget" | "while_shared" => {
                host.post(
                    "session-views/forget",
                    json!({"host_id":"mac1","grant_id":loc.view_id,"row_id":loc.row_id}),
                )
                .await;
                let result = host
                    .state
                    .vapor_store()
                    .unwrap()
                    .read_paired_session_view(
                        &SessionViewRequest {
                            query: SessionViewQuery::SessionsList,
                            host_id: "mac1".into(),
                            grant_id: loc.view_id.clone(),
                            offset: 0,
                            cursor: None,
                            locate: None,
                        },
                        &PairedSessionAudience {
                            audience: PAIRED_AUDIENCE.into(),
                            ..audience()
                        },
                        &|_| Ok(true),
                    )
                    .unwrap();
                if case == "while_shared" {
                    assert_eq!(result, SessionViewResult::Unavailable);
                } else {
                    assert!(matches!(
                        result,
                        SessionViewResult::Snapshot { total: 0, .. }
                    ));
                }
            }
            "replacement" => {
                host.task.session_id = Some(SessionId("another-wrapper".into()));
                host.state
                    .vapor_store()
                    .unwrap()
                    .upsert_task(&host.task)
                    .unwrap();
                host.task.session_id = Some(SessionId("wrapper".into()));
            }
            _ => live.store(false, Ordering::SeqCst),
        }
        assert_eq!(host.frame(true, 8).await, Value::Null, "{case}");
        for id in ["a", "b"] {
            let status = host
                .post(
                    "session-input/status",
                    json!({"subject":host.subject,"request_id":id.repeat(32)}),
                )
                .await;
            assert_eq!(status["phase"], "refused", "{case}");
        }
        let offered = host.post("session-input/read", json!(host.subject)).await;
        host.post("session-input/send",json!({"target":offered["target"],"request_id":"c".repeat(32),"timing":"reply","prompt_revision":8,"text":"Local reply."})).await;
        let reply = host.frame(true, 8).await;
        host.confirm(reply, "c", "Local reply.", false).await;
        server.abort();
        let _ = timeout(Duration::from_secs(3), server).await.unwrap();
    }
}

#[tokio::test]
async fn a_late_phone_send_waits_for_its_own_delivery_check() {
    if vapor_os::peer::process_birth(std::process::id()).is_none() {
        return;
    }
    let (mut host, loc, _, server) = fixture(&[Timing::Queue], false).await;
    let first = host.remote(&loc, queue("e")).await.unwrap();
    assert_eq!(first["phase"], "queued");
    let state = host.state.clone();
    let raw = json!({"session_id":"wrapper","instance":INSTANCE,"idle":true,"poll":2,"prompt_revision":8,
        "binding":{"pid":std::process::id(),"child_pid":std::process::id(),"provider":"codex","payer":"codex:test"}});
    let body = Bytes::from(raw.to_string());
    let check = delivery_check(&state, "wrapper", &body).await.unwrap();
    assert_eq!(
        host.remote(&loc, queue("f")).await.unwrap()["phase"],
        "queued"
    );
    {
        let db = state.vapor_store().unwrap();
        let mut sessions = state.approval_controls().0.lock().unwrap();
        let offer = sessions.get_mut("wrapper").unwrap().input.as_mut().unwrap();
        offer.idle = true;
        assert_eq!(
            offer.checked_delivery(&state, &db, Some(&check), DaemonState::now_secs()),
            None
        );
        assert_eq!(
            offer.checked_delivery(&state, &db, None, DaemonState::now_secs()),
            None
        );
    }
    let cancelled = host
        .remote(&loc, Operation::Receipt("f".repeat(32), true))
        .await
        .unwrap();
    assert_eq!(cancelled["phase"], "cancelled");
    let received = host.frame(true, 8).await;
    host.confirm(received, "e", "Phone message.", false).await;
    assert_eq!(
        host.remote(&loc, Operation::Receipt("e".repeat(32), false))
            .await
            .unwrap()["phase"],
        "submitted"
    );
    assert_eq!(host.frame(true, 9).await, Value::Null);
    server.abort();
    let _ = timeout(Duration::from_secs(3), server).await.unwrap();
}

#[tokio::test]
async fn a_phone_cannot_answer_a_permission_that_appears_before_delivery() {
    if vapor_os::peer::process_birth(std::process::id()).is_none() {
        return;
    }
    let (mut host, loc, _, server) = fixture(&[Timing::Steer, Timing::Reply], false).await;
    let permission = vapor_proto::TaskAttention {
        kind: vapor_proto::AttentionKind::Permission,
        message: "Allow this action?".into(),
        since_secs: DaemonState::now_secs(),
    };
    for (id, timing, revision, initial) in [
        ("a", Timing::Steer, 7, "outcome_unknown"),
        ("b", Timing::Reply, 8, "queued"),
    ] {
        let idle = timing == Timing::Reply;
        if idle {
            assert_eq!(host.frame(true, revision).await, Value::Null);
        }
        let send = Submission {
            request_id: id.repeat(32),
            timing,
            prompt_revision: revision,
            text: "Use the other file.".into(),
            steer_turn: (!idle).then(|| "7".repeat(32)),
        };
        let receipt = host.remote(&loc, Operation::Send(send)).await.unwrap();
        assert_eq!(receipt["phase"], initial);
        // The wrapper can still report the old prompt as the permission appears.
        host.task.attention = Some(permission.clone());
        assert_eq!(host.frame(idle, revision).await, Value::Null);
        assert!(host.remote(&loc, Operation::Read).await.is_err());
        let receipt = host
            .remote(&loc, Operation::Receipt(id.repeat(32), false))
            .await
            .unwrap();
        assert_eq!(receipt["phase"], "refused");
        host.task.attention = None;
    }
    assert_eq!(host.frame(true, 9).await, Value::Null);
    let offered = host.post("session-input/read", json!(host.subject)).await;
    assert_eq!(offered["idle"], true);
    host.post("session-input/send",json!({"target":offered["target"],"request_id":"c".repeat(32),"timing":"reply","prompt_revision":9,"text":"Local reply."})).await;
    let reply = host.frame(true, 9).await;
    host.confirm(reply, "c", "Local reply.", false).await;
    server.abort();
    let _ = timeout(Duration::from_secs(3), server).await.unwrap();
}
