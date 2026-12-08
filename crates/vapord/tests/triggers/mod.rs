//! Triggers over the daemon's own routes: a trigger on a session ending emits an
//! event and records its firing; a forged report through the v1 emit route fires
//! nothing; a web page cannot create or fire a trigger; the owner comes from the
//! token; a repeated idempotency id fires once; a test runs nothing; a trigger does
//! not fire on what its own action caused; and the cursor survives a restart.
//!
//! These run inside the `daemon_api` test binary, as the event log's tests do.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use vapor_core::RoutingPolicy;
use vapor_events::{Event, Meta, Page};
use vapor_proto::{EmitEventRequest, PoolEvent};
use vapord::http::serve_tcp;
use vapord::state::DaemonState;

const V1: &str = include_str!("../../../vapor-proto/fixtures/v1.json");
const TOKEN: &str = "local-secret";
static DIRS: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vapord-triggers-{label}-{}-{}",
        std::process::id(),
        DIRS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn session_ended() -> PoolEvent {
    let fixtures: Value = serde_json::from_str(V1).unwrap();
    serde_json::from_value(fixtures["pool_events"]["session_ended"].clone()).unwrap()
}

async fn serve(state: DaemonState) -> SocketAddr {
    state.set_local_token(TOKEN.into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = serve_tcp(listener, state).await;
    });
    addr
}

async fn raw(addr: SocketAddr, head: &str, body: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8(response).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn get(addr: SocketAddr, path: &str) -> Value {
    let (status, body) = raw(addr, &format!("GET {path} HTTP/1.1\r\nHost: {addr}"), "").await;
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

/// A write as the person's own programs send it: JSON, loopback `Host`, the token.
async fn post(addr: SocketAddr, path: &str, body: Value) -> (u16, Value) {
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAuthorization: Bearer {TOKEN}"
    );
    raw(addr, &head, &body.to_string()).await
}

async fn create(addr: SocketAddr, request: &str, definition: Value) -> Value {
    let (status, body) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": request, "command": "create", "definition": definition}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn events_of(addr: SocketAddr, event_type: &str) -> Vec<Event> {
    let body = get(
        addr,
        &format!("/v2/events?after=0&limit=500&type={event_type}"),
    )
    .await;
    serde_json::from_value::<Page>(body).unwrap().events
}

async fn firings(addr: SocketAddr, trigger: &str) -> Vec<Value> {
    get(addr, &format!("/v2/triggers/{trigger}/firings")).await["firings"]
        .as_array()
        .unwrap()
        .clone()
}

fn on_end_emit() -> Value {
    json!({
        "name": "on-end",
        "on": [{"id": "ended", "event": "session.ended"}],
        "do": [{"emit": "session-finished", "data": {"kind": "build"}}, {"notify": "A session ended"}]
    })
}

// The pull request's worked example: a trigger on a session ending emits an event,
// and its firing shows what ran.
// spec[verify trigger.action.chain]
#[tokio::test]
async fn a_trigger_on_a_session_ending_emits_an_event_and_records_its_firing() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let meta: Meta = serde_json::from_value(get(addr, "/v2/meta").await).unwrap();
    assert!(meta.has_feature("triggers"));
    assert!(meta.open_families.iter().any(|f| f.prefix == "user."));
    assert!(!meta.event_types.iter().any(|t| t.name == "trigger.emitted"));
    let trigger = create(addr, "create-1", on_end_emit()).await;
    assert_eq!(trigger["owner"], "user");
    assert_eq!(trigger["revision"], 1);
    state.run_triggers().await.unwrap();

    state.emit_event(session_ended());
    assert_eq!(state.run_triggers().await.unwrap(), 1);
    let ended = events_of(addr, "session.ended").await;
    let fired = events_of(addr, "trigger.fired").await;
    let emitted = events_of(addr, "user.session-finished").await;
    assert_eq!((ended.len(), fired.len(), emitted.len()), (1, 1, 1));
    assert_eq!(fired[0].cause, Some(ended[0].seq));
    assert_eq!(emitted[0].cause, Some(fired[0].seq));
    assert_eq!(emitted[0].depth, fired[0].depth + 1);
    assert_eq!(
        emitted[0].source,
        format!("trigger/{}", trigger["id"].as_str().unwrap())
    );
    assert_eq!(emitted[0].data, json!({"kind": "build"}));
    let list = firings(addr, "on-end").await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["state"], "done");
    assert_eq!(list[0]["key"], format!("event/{}", ended[0].seq));
    assert_eq!(
        list[0]["result"],
        json!([{"emit": "user.session-finished"}, {"notify": "A session ended", "recorded": true}])
    );
    // Nothing a session said reaches what the trigger wrote.
    // spec[verify event.content.no-prompt-text]
    for event in fired.iter().chain(&emitted) {
        let text = event.data.to_string();
        assert!(
            !text.contains("transcript") && !text.contains("jsonl") && !text.contains("src/"),
            "{text}"
        );
    }
    // A second pass finds nothing new.
    assert_eq!(state.run_triggers().await.unwrap(), 0);
}

// spec[verify trigger.match.no-legacy]
#[tokio::test]
async fn a_forged_session_ended_through_the_v1_emit_route_fires_no_trigger() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    create(addr, "create-1", on_end_emit()).await;
    let mut legacy = on_end_emit();
    legacy["name"] = json!("accepts-legacy");
    legacy["on"][0]["match"] = json!({"trust": ["legacy"]});
    create(addr, "create-2", legacy).await;
    state.run_triggers().await.unwrap();

    let body = serde_json::to_string(&EmitEventRequest {
        event: session_ended(),
    })
    .unwrap();
    let head =
        format!("POST /v1/events/emit HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json");
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 204"));

    state.run_triggers().await.unwrap();
    assert!(
        firings(addr, "on-end").await.is_empty(),
        "a legacy event fires no ordinary trigger"
    );
    assert_eq!(
        firings(addr, "accepts-legacy").await.len(),
        1,
        "a trigger that names legacy fires"
    );
    let emitted = events_of(addr, "user.session-finished").await;
    assert_eq!(emitted.len(), 1);
    assert_eq!(
        emitted[0].trust.as_str(),
        "legacy",
        "what a legacy event causes stays legacy"
    );
}

// spec[verify trigger.write.page-guard]
// spec[verify trigger.write.token]
#[tokio::test]
async fn a_web_page_cannot_create_change_or_fire_a_trigger() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let trigger = create(addr, "create-1", on_end_emit()).await;
    let id = trigger["id"].as_str().unwrap().to_owned();
    let port = addr.port();
    let writes = [
        (
            "/v2/triggers/commands".to_owned(),
            json!({"request_id": "page-1", "command": "create", "definition": {"name": "evil", "on": [{"event": "session.ended"}], "do": [{"notify": "x"}]}}),
        ),
        (
            "/v2/triggers/commands".to_owned(),
            json!({"request_id": "page-2", "command": "disable", "trigger": "on-end"}),
        ),
        (
            format!("/v2/triggers/{id}/fire"),
            json!({"request_id": "page-3"}),
        ),
    ];
    let auth = format!("\r\nAuthorization: Bearer {TOKEN}");
    let json_type = "\r\nContent-Type: application/json";
    for (path, body) in &writes {
        let cases = [
            (
                format!("Host: {addr}{json_type}{auth}\r\nOrigin: https://evil.example"),
                403,
            ),
            (
                format!("Host: {addr}{json_type}{auth}\r\nOrigin: null"),
                403,
            ),
            (
                format!("Host: {addr}{json_type}{auth}\r\nSec-Fetch-Site: cross-site"),
                403,
            ),
            // DNS rebinding: the page's own name resolves to 127.0.0.1.
            (format!("Host: evil.example:{port}{json_type}{auth}"), 403),
            // A form post cannot set the JSON type without a preflight no route grants.
            (
                format!("Host: {addr}\r\nContent-Type: text/plain{auth}"),
                403,
            ),
            (format!("Host: {addr}{json_type}"), 401),
            (
                format!("Host: {addr}{json_type}\r\nAuthorization: Bearer guessed"),
                401,
            ),
        ];
        for (headers, want) in cases {
            let (status, reply) = raw(
                addr,
                &format!("POST {path} HTTP/1.1\r\n{headers}"),
                &body.to_string(),
            )
            .await;
            assert_eq!(status, want, "{path} with {headers:?}: {reply}");
        }
    }
    let list = get(addr, "/v2/triggers").await;
    assert_eq!(list["triggers"].as_array().unwrap().len(), 1);
    assert_eq!(list["triggers"][0]["enabled"], true);
    assert!(firings(addr, "on-end").await.is_empty());
    assert_eq!(
        events_of(addr, "trigger.").await.len(),
        1,
        "only the person's create is recorded"
    );
}

// spec[verify trigger.owner.from-token]
// spec[verify trigger.owner.required]
#[tokio::test]
async fn the_owner_comes_from_the_token_and_never_from_the_request() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let (status, body) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "r1", "command": "create", "owner": "core", "definition": on_end_emit()}),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(body["error"].as_str().unwrap().contains("token"));
    let mut inside = on_end_emit();
    inside["owner"] = json!("plugin/forum");
    let (status, _) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "r2", "command": "create", "definition": inside}),
    )
    .await;
    assert_eq!(status, 400);
    let created = create(addr, "r3", on_end_emit()).await;
    assert_eq!(created["owner"], "user");
    let created_event = &events_of(addr, "trigger.created").await[0];
    assert_eq!(created_event.data["owner"], "user");
}

// spec[verify trigger.manual.fire]
#[tokio::test]
async fn a_repeated_idempotency_id_fires_once() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let trigger = create(addr, "create-1", on_end_emit()).await;
    let path = format!("/v2/triggers/{}/fire", trigger["id"].as_str().unwrap());
    let (status, first) = post(addr, &path, json!({"request_id": "fire-1"})).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["state"], "done");
    assert_eq!(first["key"], "manual/fire-1");
    let (status, second) = post(addr, &path, json!({"request_id": "fire-1"})).await;
    assert_eq!(status, 200);
    assert_eq!(second["id"], first["id"]);
    assert_eq!(events_of(addr, "trigger.fired").await.len(), 1);
    assert_eq!(events_of(addr, "user.session-finished").await.len(), 1);
    // The evaluator sees the firing's own events and does nothing more with them.
    state.run_triggers().await.unwrap();
    assert_eq!(firings(addr, "on-end").await.len(), 1);
    let (status, _) = post(addr, &path, json!({"request_id": "fire-2"})).await;
    assert_eq!(status, 200);
    assert_eq!(firings(addr, "on-end").await.len(), 2);
}

// spec[verify trigger.manual.test]
#[tokio::test]
async fn a_test_evaluates_a_recorded_event_and_runs_nothing() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    state.emit_event(session_ended());
    let ended = events_of(addr, "session.ended").await[0].seq;
    // Created after the event, so the evaluator would never fire it on that event.
    let trigger = create(addr, "create-1", on_end_emit()).await;
    let id = trigger["id"].as_str().unwrap();
    let head = get(addr, "/v2/meta").await["log"]["head"].clone();
    let (status, answer) = post(
        addr,
        &format!("/v2/triggers/{id}/test"),
        json!({"event": ended}),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["outcome"], "fire");
    assert_eq!(answer["source"], "ended");
    let (_, miss) = post(
        addr,
        &format!("/v2/triggers/{id}/test"),
        json!({"event": 1 + ended}),
    )
    .await;
    assert_eq!(miss["outcome"], "no_match");
    assert_eq!(
        get(addr, "/v2/meta").await["log"]["head"],
        head,
        "a test records nothing"
    );
    assert!(firings(addr, id).await.is_empty());
}

// spec[verify trigger.loop.self]
#[tokio::test]
async fn a_trigger_does_not_fire_on_events_its_own_action_caused() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let echo =
        json!({"name": "echo", "on": [{"event": "user.echoed"}], "do": [{"emit": "echoed"}]});
    let a = create(addr, "create-a", echo.clone()).await;
    let mut other = echo.clone();
    other["name"] = json!("listener");
    other["do"] = json!([{"notify": "heard"}]);
    create(addr, "create-b", other).await;
    state.run_triggers().await.unwrap();
    let (status, _) = post(
        addr,
        &format!("/v2/triggers/{}/fire", a["id"].as_str().unwrap()),
        json!({"request_id": "go"}),
    )
    .await;
    assert_eq!(status, 200);
    state.run_triggers().await.unwrap();
    // echo's emit is heard by listener, and never by echo itself.
    assert_eq!(firings(addr, "echo").await.len(), 1);
    assert_eq!(firings(addr, "listener").await.len(), 1);
    assert_eq!(events_of(addr, "user.echoed").await.len(), 1);
    assert!(events_of(addr, "trigger.suppressed").await.is_empty());
}

// spec[verify trigger.fire.once]
#[tokio::test]
async fn the_evaluator_resumes_from_its_cursor_after_a_restart() {
    let dir = temp_dir("restart");
    let pool = dir.join("pool.json");
    let first =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(pool.clone()), None).unwrap();
    let addr = serve(first.clone()).await;
    create(addr, "create-1", on_end_emit()).await;
    first.run_triggers().await.unwrap();
    first.emit_event(session_ended());
    assert_eq!(first.run_triggers().await.unwrap(), 1);
    // A second ending lands while the daemon is stopped, as far as the evaluator knows.
    first.emit_event(session_ended());
    drop(first);
    let second = DaemonState::load_or_new(RoutingPolicy::default(), Some(pool), None).unwrap();
    let addr = serve(second.clone()).await;
    assert_eq!(
        second.run_triggers().await.unwrap(),
        1,
        "only the event after the cursor fires"
    );
    assert_eq!(second.run_triggers().await.unwrap(), 0);
    assert_eq!(firings(addr, "on-end").await.len(), 2);
    assert_eq!(events_of(addr, "user.session-finished").await.len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn commands_are_idempotent_revisioned_and_refuse_parts_not_built() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let first = create(addr, "create-1", on_end_emit()).await;
    assert_eq!(
        create(addr, "create-1", on_end_emit()).await["id"],
        first["id"]
    );
    let (status, _) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "d1", "command": "disable", "trigger": "on-end", "expected_revision": 5}),
    )
    .await;
    assert_eq!(status, 409);
    let (status, disabled) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "d2", "command": "disable", "trigger": "on-end", "expected_revision": 1}),
    )
    .await;
    assert_eq!((status, disabled["enabled"].clone()), (200, json!(false)));
    let mut run = on_end_emit();
    run["name"] = json!("runs");
    run["do"] = json!([{"start": "./notify.sh"}]);
    let (status, body) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "c2", "command": "create", "definition": run}),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().contains("not built yet"),
        "{body}"
    );
    let (status, _) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "rm", "command": "remove", "trigger": "on-end"}),
    )
    .await;
    assert_eq!(status, 200);
    assert!(
        get(addr, "/v2/triggers").await["triggers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        events_of(addr, "trigger.").await.len(),
        3,
        "created, updated, and removed"
    );
}

// A reentrant trigger that fires on its own emitted events stops at the depth
// limit with one suppressed firing, and the evaluator goes quiet.
// spec[verify trigger.loop.depth]
#[tokio::test]
async fn a_reentrant_loop_stops_at_the_depth_limit() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let echo = create(
        addr,
        "create-1",
        json!({"name": "echo", "on": [{"event": "user.again"}], "do": [{"emit": "again"}], "reentrant": true}),
    )
    .await;
    state.run_triggers().await.unwrap();
    let path = format!("/v2/triggers/{}/fire", echo["id"].as_str().unwrap());
    assert_eq!(post(addr, &path, json!({"request_id": "go"})).await.0, 200);
    let mut passes = 0;
    while state.run_triggers().await.unwrap() > 0 {
        passes += 1;
        assert!(passes < 32, "the loop did not stop");
    }
    let suppressed = events_of(addr, "trigger.suppressed").await;
    assert_eq!(suppressed.len(), 1);
    assert!(
        suppressed[0].data["reason"]
            .as_str()
            .unwrap()
            .contains("16")
    );
    let deepest = events_of(addr, "trigger.")
        .await
        .iter()
        .map(|e| e.depth)
        .max()
        .unwrap();
    assert!(deepest <= vapor_triggers::MAX_DEPTH + 2, "{deepest}");
}

// Routes take a trigger's name whole, commands refuse keys they would ignore,
// and the limits on a definition and a body are refused by name.
#[tokio::test]
async fn routes_name_triggers_exactly_and_commands_refuse_what_they_ignore() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    for (request, name) in [("c1", "foo"), ("c2", "triggersfoo"), ("c3", "triggers")] {
        let mut spec = on_end_emit();
        spec["name"] = json!(name);
        create(addr, request, spec).await;
    }
    assert_eq!(
        get(addr, "/v2/triggers/triggersfoo").await["name"],
        "triggersfoo"
    );
    assert_eq!(get(addr, "/v2/triggers/triggers").await["name"], "triggers");
    let fired = post(
        addr,
        "/v2/triggers/triggersfoo/fire",
        json!({"request_id": "f"}),
    )
    .await;
    assert_eq!(fired.1["key"], "manual/f");
    assert!(firings(addr, "foo").await.is_empty());

    for (body, key) in [
        (
            json!({"request_id": "x1", "command": "disable", "trigger": "foo", "definition": on_end_emit()}),
            "definition",
        ),
        (
            json!({"request_id": "x2", "command": "enable", "trigger": "foo", "enabled": false}),
            "enabled",
        ),
        (
            json!({"request_id": "x3", "command": "create", "definition": on_end_emit(), "expected_revision": 1}),
            "expected_revision",
        ),
    ] {
        let (status, answer) = post(addr, "/v2/triggers/commands", body).await;
        assert_eq!(status, 400);
        assert!(answer["error"].as_str().unwrap().contains(key), "{answer}");
    }

    let mut big = on_end_emit();
    big["name"] = json!("big");
    big["on"][0]["match"] = json!({"data": {"k": vec!["v".repeat(200); 100]}});
    let (status, answer) = post(
        addr,
        "/v2/triggers/commands",
        json!({"request_id": "b", "command": "create", "definition": big}),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        answer["error"].as_str().unwrap().contains("16384 bytes"),
        "{answer}"
    );
    let huge =
        json!({"request_id": "h", "command": "create", "definition": {"name": "x".repeat(70_000)}});
    assert_eq!(post(addr, "/v2/triggers/commands", huge).await.0, 413);

    // A registered type this daemon does not record yet is accepted with a warning.
    let later =
        json!({"name": "later", "on": [{"event": "schedule.due"}], "do": [{"notify": "x"}]});
    let created = create(addr, "l", later).await;
    assert!(
        created["warnings"][0]
            .as_str()
            .unwrap()
            .contains("schedule.due"),
        "{created}"
    );
}

// `update` replaces a definition: it checks the revision and the definition, keeps
// the owner and whether the trigger is enabled, and a firing recorded under the
// old definition runs nothing.
#[tokio::test]
async fn update_checks_its_revision_and_definition_and_keeps_the_rest() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let addr = serve(state.clone()).await;
    let id = create(addr, "c", on_end_emit()).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let command = |request: &str, extra: Value| {
        let mut body = json!({"request_id": request, "command": "update", "trigger": "on-end", "definition": on_end_emit()});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let mut ran = on_end_emit();
    ran["do"] = json!([{"run": "make"}]);
    let mut big = on_end_emit();
    big["on"][0]["match"] = json!({"data": {"k": vec!["v".repeat(200); 100]}});
    for (body, status) in [
        (command("u1", json!({"expected_revision": 7})), 409),
        (command("u2", json!({"enabled": true})), 400),
        (command("u3", json!({"owner": "someone"})), 400),
        (command("u4", json!({"definition": ran})), 400),
        (command("u5", json!({"definition": big})), 400),
    ] {
        let (got, answer) = post(addr, "/v2/triggers/commands", body).await;
        assert_eq!(got, status, "{answer}");
    }

    let disable = json!({"request_id": "d", "command": "disable", "trigger": "on-end"});
    assert_eq!(post(addr, "/v2/triggers/commands", disable).await.0, 200);
    // A firing recorded under revision 2, and not finished, as a crash leaves it.
    let db = state.vapor_store().unwrap();
    let row = db.trigger(&id).unwrap().unwrap();
    let at = vapor_events::Timestamp::from_millis(1);
    let starting = vapor_store::triggers::NewFiring {
        id: format!("{id}:manual/old"),
        trigger: id.clone(),
        trigger_name: row.name.clone(),
        revision: row.revision,
        key: "manual/old".into(),
        source: "manual".into(),
        suppressed: None,
        count: 1,
        first_event: None,
        last_event: None,
        first: at,
        last: at,
        trust: vapor_events::Trust::Internal,
        depth: 0,
        refs: Default::default(),
        root: None,
        merge: false,
    };
    db.record_firings(&state.host_id().0, None, None, &[starting], at)
        .ok()
        .unwrap();

    let mut renamed = on_end_emit();
    renamed["do"] = json!([{"notify": "changed"}]);
    let (status, updated) = post(
        addr,
        "/v2/triggers/commands",
        command(
            "u6",
            json!({"definition": renamed, "expected_revision": row.revision}),
        ),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    let shown = get(addr, "/v2/triggers/on-end").await;
    assert_eq!(shown["enabled"], false, "{shown}");
    assert_eq!(shown["owner"], "user");
    assert_eq!(shown["revision"], row.revision + 1);
    assert_eq!(shown["definition"]["do"][0]["notify"], "changed");

    state.run_triggers().await.unwrap();
    let old = &firings(addr, "on-end").await[0];
    assert_eq!(old["state"], "failed", "{old}");
    assert!(old["reason"].as_str().unwrap().contains("changed"), "{old}");
    assert!(events_of(addr, "user.session-finished").await.is_empty());
}

// A real command, through the plugin sandbox: the folder's script reads the event
// on standard input and sees the firing id and no token; it cannot write beside its
// folder, and can write its `data` folder; its output is kept up to the limit with
// a mark; its exit status fails the firing; and its output never reaches an event.
// The one test that starts a process: one helper and one shell, builtins only.
// spec[verify plugin.isolation.sandbox]
// spec[ref trigger.external.no-authority]
#[cfg(unix)]
#[tokio::test]
async fn a_run_action_runs_its_command_in_the_sandbox_with_the_event_on_stdin() {
    /// Arguments that would open the sandbox were they read as its options.
    const WIDEN: [&str; 6] = [
        "./run.sh",
        "arg one",
        "-p",
        "(version 1)(allow default)",
        "-D",
        "PACKAGE=/",
    ];
    // The daemon finds the sandbox helper beside its own executable, as installed,
    // so this runs in the one copy of this binary in that layout that it shares
    // with the other tests needing it.
    if crate::ran_in_installed_copy().await {
        return;
    }
    #[cfg(target_os = "macos")]
    let _slot = crate::NATIVE_FIXTURES.acquire().await.unwrap();
    let dir = temp_dir("run");
    let state =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap();
    let addr = serve(state.clone()).await;
    let trigger = create(
        addr,
        "create-run",
        json!({"name": "runs", "on": [{"event": "session.ended"}],
               "do": [{"run": WIDEN, "timeout_secs": 30}, {"emit": "after"}]}),
    )
    .await;
    // A command cannot widen its sandbox through its arguments: a first argument
    // that would be read as an option of what starts the sandbox is refused when the
    // trigger is written, and the arguments after the program reach the program.
    for (n, argv) in [
        json!(["-p", "(version 1)(allow default)", "./run.sh"]),
        json!(["-D", "PACKAGE=/", "./run.sh"]),
    ]
    .into_iter()
    .enumerate()
    {
        let (status, body) = post(
            addr,
            "/v2/triggers/commands",
            json!({"request_id": format!("widen-{n}"), "command": "create",
                   "definition": {"name": "widen", "on": [{"event": "session.ended"}],
                                  "do": [{"run": argv}]}}),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("does not begin with '-'"),
            "{body}"
        );
    }
    let shown = get(addr, "/v2/triggers/runs").await;
    assert_eq!(shown["runs"], json!([WIDEN]));
    let folder = PathBuf::from(shown["folder"].as_str().unwrap());
    assert_eq!(folder, dir.join("triggers/runs"));
    std::fs::create_dir_all(&folder).unwrap();
    let script = folder.join("run.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nread -r event\n\
         printf '%s|%s|%s|' \"$VAPOR_FIRING\" \"${VAPOR_AUTH_TOKEN:-none}\" \"$1\"\n\
         case \"$event\" in *'\"type\":\"session.ended\"'*) printf 'event|' ;; esac\n\
         printf escaped > ../escaped 2>/dev/null || printf 'confined|'\n\
         printf kept > data/kept && printf 'data|'\n\
         x=x; for n in 1 2 3 4 5 6 7 8 9 10 11 12; do x=$x$x; done; printf %s \"$x\"\n\
         exit 3\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    state.run_triggers().await.unwrap();
    state.emit_event(session_ended());
    state.run_triggers().await.unwrap();
    state.runs_settled(0).await;
    let firing = firings(addr, "runs").await[0].clone();
    assert_eq!(firing["state"], "failed", "{firing}");
    assert!(
        firing["reason"].as_str().unwrap().contains("status 3"),
        "{firing}"
    );
    let stdout = firing["result"][0]["stdout"].as_str().unwrap();
    let id = firing["id"].as_str().unwrap();
    assert!(
        stdout.starts_with(&format!("{id}|none|arg one|event|confined|data|xxx")),
        "{stdout}"
    );
    assert!(stdout.ends_with("more bytes not kept]"), "{stdout}");
    assert!(!dir.join("triggers/escaped").exists());
    assert_eq!(
        std::fs::read_to_string(folder.join("data/kept")).unwrap(),
        "kept"
    );
    assert!(events_of(addr, "user.after").await.is_empty());
    let failed = events_of(addr, "trigger.action.failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].data["exit_code"], 3);
    assert!(!failed[0].data.to_string().contains("xxx"));
    assert_eq!(trigger["owner"], "user");
    let _ = std::fs::remove_dir_all(dir);
}
