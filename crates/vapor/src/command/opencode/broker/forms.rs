// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Own the same private stdio lease as OpenCode's standalone launcher.
//! The TUI and this reader connect to that one server. No server discovery,
//! listening address override, shared password, plugin, or saved permission.

use super::{Activity, START, Target, login, peer};
use crate::VaporClient;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Request, body::Bytes, header};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    net::{Ipv4Addr, SocketAddr},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::TcpStream,
    process::Child,
    sync::{broadcast, watch},
    time::{sleep, timeout},
};
use vapor_notify::question::{DECLINE_TOOL, Field, OpenCode, PERMIT_TOOL};
use vapor_providers::question_is_public;

// Include the user, at most 24 model steps, the idle marker, and room for
// another prompt to arrive while OpenCode commits the final message.
const MESSAGES: &str = "message?order=desc&limit=32";

const DEFAULT_RESPONSE_LIMIT: usize = 128 * 1024;

fn session_request(conversation: &str, route: &str) -> (String, usize) {
    if route.is_empty() {
        return (
            format!("/api/session/{conversation}"),
            DEFAULT_RESPONSE_LIMIT,
        );
    }
    let limit = if route == MESSAGES {
        2 * 1024 * 1024
    } else {
        DEFAULT_RESPONSE_LIMIT
    };
    (format!("/api/session/{conversation}/{route}"), limit)
}

pub(super) struct Server {
    process: Child,
    _lease: tokio::process::ChildStdin,
    endpoint: Endpoint,
    drain: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.drain.abort();
    }
}

#[derive(Clone)]
pub(super) struct Endpoint {
    address: SocketAddr,
    password: String,
    conversation: String,
    pid: u32,
    birth: String,
}

fn id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix)
        .is_some_and(|v| v.len() == 26 && v.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn address(line: &[u8]) -> Option<SocketAddr> {
    let data: Value = serde_json::from_slice(line).ok()?;
    let url = data["url"].as_str()?.trim_end_matches('/');
    let port = url.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok()?;
    (port > 0).then(|| (Ipv4Addr::LOCALHOST, port).into())
}

// OpenCode can publish its built-in models before it applies the provider
// configuration. The TUI submits --prompt as soon as it sees any model.
async fn wait_for_model<F: Future<Output = Option<Value>>>(
    provider: &str,
    model: &str,
    mut read: impl FnMut() -> F,
) -> Result<(), &'static str> {
    timeout(Duration::from_secs(30), async {
        let mut delay = Duration::from_millis(25);
        loop {
            if let Some(current) = read().await
                && current["providerID"] == provider
                && current["id"] == model
            {
                return;
            }
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(500));
        }
    })
    .await
    .map_err(|_| "OpenCode couldn't load the selected model. Vapor sent no prompt. Start the session again.")
}

impl Server {
    pub(super) async fn start(command: Command, conversation: &str) -> Result<Self, &'static str> {
        if !id(conversation, "ses_") {
            return Err(START);
        }
        let password = URL_SAFE_NO_PAD.encode(login::random::<32>()?);
        let mut process = tokio::process::Command::from(command)
            .args(["serve", "--stdio", "--port", "0"])
            .env("OPENCODE_PASSWORD", &password)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| START)?;
        let pid = process.id().ok_or(START)?;
        let birth = peer::process_birth(pid).ok_or(START)?;
        let mut out = BufReader::new(process.stdout.take().ok_or(START)?);
        let mut line = Vec::new();
        timeout(
            Duration::from_secs(30),
            (&mut out).take(1024).read_until(b'\n', &mut line),
        )
        .await
        .map_err(|_| START)?
        .map_err(|_| START)?;
        let address = address(&line)
            .filter(|_| line.ends_with(b"\n"))
            .ok_or(START)?;
        let drain = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut out, &mut tokio::io::sink()).await;
        });
        let _lease = process.stdin.take().ok_or(START)?;
        Ok(Self {
            process,
            _lease,
            drain,
            endpoint: Endpoint {
                pid,
                birth,
                address,
                password,
                conversation: conversation.into(),
            },
        })
    }
    pub(super) fn pid(&self) -> u32 {
        self.endpoint.pid
    }
    pub(super) fn live(&mut self) -> bool {
        matches!(self.process.try_wait(), Ok(None))
    }
    pub(super) async fn connect(
        &mut self,
        tui: &mut Command,
        target: &Target,
    ) -> Result<(), &'static str> {
        let provider = target.provider();
        let model = target.model();
        // A paid handoff can be canceled while the original terminal is live.
        if !matches!(target, Target::Cloud(cloud) if cloud.fallback.is_some()) {
            eprintln!("Starting OpenCode with {provider}/{model}…");
        }
        tokio::select! {
            _ = self.process.wait() => return Err(START),
            ready = wait_for_model(provider, model, || self.endpoint.exchange("/api/model/default", None, DEFAULT_RESPONSE_LIMIT)) => ready?,
        }
        tui.arg("--server")
            .arg(format!("http://{}", self.endpoint.address))
            .env("OPENCODE_PASSWORD", &self.endpoint.password);
        Ok(())
    }
    pub(super) fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }
    pub(super) async fn ended(&mut self) {
        // Child::wait closes stdin, which would end the lease at startup.
        let _ = self.process.wait().await;
    }
}

// The default applies to fresh sessions. OpenCode keeps a model on each
// saved conversation and can retain it after it leaves the catalog.
fn resume_model(
    row: &Value,
    session: &str,
    folder: &str,
    provider: &str,
    model: &str,
) -> Option<bool> {
    if row["id"] != session
        || !row["parentID"].is_null()
        || row["location"]["directory"] != folder
        || row["model"]["providerID"] != provider
    {
        return None;
    }
    let matches = row["model"]["id"].as_str()? == model;
    if !matches && row["time"]["busy"].as_u64().unwrap_or(0) > row["time"]["idle"].as_u64()? {
        return None;
    }
    Some(matches)
}

impl Endpoint {
    pub(super) async fn resume(&self, provider: &str, model: &str) -> Result<(), &'static str> {
        const MISSING: &str = "Vapor couldn’t verify the saved OpenCode session and model. Reopen the session from its original folder.";
        let folder = std::env::current_dir()
            .and_then(|p| p.canonicalize())
            .map_err(|_| MISSING)?;
        let folder = folder.to_str().ok_or(MISSING)?;
        let check = |row: &Value| resume_model(row, &self.conversation, folder, provider, model);
        if check(&self.request("", None).await.ok_or(MISSING)?).ok_or(MISSING)? {
            return Ok(());
        }
        let choice = json!({"model":{"providerID":provider,"id":model}});
        // A lost receipt must not submit a prompt or repeat the change.
        let _ = self.request("model", Some(choice)).await;
        match self.request("", None).await.as_ref().and_then(check) {
            Some(true) => Ok(()),
            _ => Err(MISSING),
        }
    }

    async fn request(&self, path: &str, body: Option<Value>) -> Option<Value> {
        let (path, limit) = session_request(&self.conversation, path);
        timeout(Duration::from_secs(2), self.exchange(&path, body, limit))
            .await
            .ok()?
    }
    async fn exchange(&self, path: &str, body: Option<Value>, limit: usize) -> Option<Value> {
        let socket = TcpStream::connect(self.address).await.ok()?;
        let local = socket.local_addr().ok()?;
        let pid = self.pid;
        let address = self.address;
        // connect can return before the server has accepted the socket.
        // Only retry ownership of this connection, never the request.
        let mut pause = 1;
        loop {
            let birth = self.birth.clone();
            if tokio::task::spawn_blocking(move || {
                peer::process_birth(pid) == Some(birth)
                    && peer::owns_loopback_connection(pid, address, local)
            })
            .await
            .ok()?
            {
                break;
            }
            if pause > 128 {
                return None;
            }
            sleep(Duration::from_millis(pause)).await;
            pause *= 2;
        }
        let auth = STANDARD.encode(format!("opencode:{}", self.password));
        let write = body.is_some();
        let bytes = match body {
            Some(data) => serde_json::to_vec(&data).ok()?,
            None => vec![],
        };
        let req = Request::builder()
            .method(if write { "POST" } else { "GET" })
            .uri(path)
            .header(header::HOST, address.to_string())
            .header(header::AUTHORIZATION, format!("Basic {auth}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::from(bytes)))
            .ok()?;
        let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(socket))
            .await
            .ok()?;
        let response = async move {
            let res = send.send_request(req).await.ok()?;
            if write {
                return (res.status() == 204).then_some(Value::Null);
            }
            if res.status() != 200 {
                return None;
            }
            let bytes = Limited::new(res.into_body(), limit)
                .collect()
                .await
                .ok()?
                .to_bytes();
            let mut value = serde_json::from_slice::<Value>(&bytes).ok()?;
            Some(value.get_mut("data")?.take())
        };
        tokio::pin!(response);
        tokio::select! {reply=&mut response=>reply,end=conn=>{end.ok()?;response.await}}
    }

    // [work.request] The broker can settle a charge even if the person
    // interrupted the turn. Wait for OpenCode to confirm its own outcome.
    // This reads only the private server and never starts another model step.
    pub(super) async fn followups(
        &self,
        mut stops: broadcast::Receiver<(u64, String)>,
        provider: &str,
        on_answer: impl Fn(vapor_proto::work::Answer),
    ) {
        loop {
            let (started_ms, model) = match stops.recv().await {
                Ok(stop) => stop,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            for pause in [40, 160, 600] {
                sleep(Duration::from_millis(pause)).await;
                let Some(messages) = self.request(MESSAGES, None).await else {
                    continue;
                };
                let Some((request, response)) =
                    super::answers::settled(&messages, started_ms, &model, provider)
                else {
                    continue;
                };
                if let Some(answer) = vapor_core::obligations::extract(request, &response) {
                    on_answer(answer);
                }
                break;
            }
        }
    }
}

// Only the built-in question tool has this shape. A hidden field, validator,
// arbitrary value mapping, saved action, or external form is outside this route.
fn fields(item: &Value) -> Option<Vec<Field>> {
    let metadata = &item["metadata"];
    if metadata["kind"] != "question"
        || !metadata["tool"]["id"].is_string()
        || ![item, metadata, &metadata["tool"]]
            .into_iter()
            .all(question_is_public)
    {
        return None;
    }
    let rows = item["fields"].as_array()?;
    if !(1..=8).contains(&rows.len()) {
        return None;
    }
    let mut fields = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if !question_is_public(row)
            || row["key"] != format!("q{i}")
            || row["custom"] != true
            || row.as_object()?.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "key" | "title" | "description" | "type" | "options" | "custom"
                )
            })
        {
            return None;
        }
        let many = match row["type"].as_str()? {
            "string" => false,
            "multiselect" => true,
            _ => return None,
        };
        // [queue.first] The field name gets one row. A blank line
        // separates the question from the descriptions and review.
        let title = row["title"].as_str()?.replace('\n', " ");
        let question = row["description"].as_str()?.trim_start_matches('\n');
        if question.trim().is_empty() {
            return None;
        }
        let mut prompt = if rows.len() == 1 {
            format!("{title}\n{question}")
        } else {
            format!("{title} · {} of {}\n{question}", i + 1, rows.len())
        };
        let mut labels = Vec::new();
        for opt in row["options"].as_array()? {
            if opt["value"] != opt["label"] {
                return None;
            }
            let label = opt["label"].as_str()?;
            labels.push(label.into());
            if let Some(desc) = opt.get("description") {
                prompt.push_str(&format!("\n\n{label}\n{}", desc.as_str()?));
            }
        }
        let field = Field {
            prompt,
            labels,
            many,
        };
        if !field.valid() {
            return None;
        }
        fields.push(field);
    }
    Some(fields)
}

fn pending(conversation: &str, kind: &str, item: &Value) -> Option<String> {
    if item["sessionID"] != conversation {
        return None;
    }
    let key = item["id"].as_str()?;
    match kind {
        "permission"
            if id(key, "per_")
                && item["action"] == "question"
                && item["resources"] == json!(["*"])
                && item["source"]["type"] == "tool"
                && item["source"]["id"].is_string()
                && item.get("message").is_none() => {}
        "form" if id(key, "frm_") && fields(item).is_some() => {}
        _ => return None,
    }
    Some(format!("{kind}/{key}"))
}

async fn collect(
    client: &VaporClient,
    session: &str,
    item: &Value,
) -> Option<(String, Option<Value>)> {
    if item["id"].as_str()?.starts_with("per_") {
        let answer = client
            .ask_opencode(session, OpenCode::PermitQuestion)
            .await?;
        return if answer.values == [PERMIT_TOOL] {
            Some((answer.id, Some(json!({"decision":"once"}))))
        } else if answer.values == [DECLINE_TOOL] {
            Some((answer.id, Some(json!({"decision":"reject"}))))
        } else {
            None
        };
    }
    let fields = fields(item)?;
    let mut result = json!({});
    let mut receipt = None;
    let mut review = "Send these answers together?".to_owned();
    for (i, f) in fields.iter().enumerate() {
        let choice = client
            .ask_opencode(
                session,
                OpenCode::Field {
                    field: f.clone(),
                    staged: fields.len() > 1,
                },
            )
            .await?;
        receipt = Some(choice.id);
        let selected = choice.values;
        if selected.is_empty()
            || (!f.many && selected.len() != 1)
            || f.many && selected.iter().any(|s| !f.labels.contains(s))
        {
            return None;
        }
        review.push_str(&format!(
            "\n\n{}\n{}",
            item["fields"][i]["description"].as_str()?,
            selected.join(", ")
        ));
        result[format!("q{i}")] = if f.many {
            json!(selected)
        } else {
            json!(selected[0])
        };
    }
    if fields.len() > 1 {
        let confirm = Field {
            prompt: review,
            labels: vec!["Send answers".into(), "Return to OpenCode".into()],
            many: false,
        };
        let choice = client
            .ask_opencode(
                session,
                OpenCode::Field {
                    field: confirm,
                    staged: false,
                },
            )
            .await?;
        if choice.values != ["Send answers"] {
            return Some((choice.id, None));
        }
        receipt = Some(choice.id);
    }
    Some((receipt?, Some(json!({"answer":result}))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Unsent,
    Posted,
    Returned,
}

fn poll_delay(active: Activity, empty: usize) -> Option<Duration> {
    match (active, empty) {
        (Activity::Starting | Activity::Retrying { .. } | Activity::Failed(_), _) => None,
        (_, 0..=3) => Some(Duration::from_millis(650)),
        (Activity::Working, _) => Some(Duration::from_secs(5)),
        (Activity::Idle, _) => None,
    }
}

impl Endpoint {
    async fn current(&self, path: &str, item: &Value) -> bool {
        let Some(mut detail) = self.request(path, None).await else {
            return false;
        };
        if path.starts_with("form/")
            && detail.as_object_mut().and_then(|m| m.remove("state"))
                != Some(json!({"status":"pending"}))
        {
            return false;
        }
        detail == *item
    }

    async fn relay(
        &self,
        client: &VaporClient,
        session: &str,
        path: &str,
        item: &Value,
    ) -> Delivery {
        let answer = collect(client, session, item);
        tokio::pin!(answer);
        let (id, data) = loop {
            tokio::select! {
                result=&mut answer=> match result {
                    Some(value)=>break value,
                    None=>return Delivery::Unsent,
                },
                _=sleep(Duration::from_secs(2))=>{
                    if !self.current(path,item).await {return Delivery::Unsent;}
                }
            }
        };
        // The user may deliberately hand back a multi-page form. Only a
        // successful response from the private form API acknowledges a POST.
        let (delivery, accepted) = match data {
            None => (Delivery::Returned, true),
            Some(_) if !self.current(path, item).await => (Delivery::Unsent, false),
            Some(body) => {
                let ok = self
                    .request(&format!("{path}/reply"), Some(body))
                    .await
                    .is_some();
                (Delivery::Posted, ok)
            }
        };
        let _ = client
            .ask_opencode(session, OpenCode::Receipt { id, accepted })
            .await;
        delivery
    }

    // A second Working can be the start of a tool call. Short polling covers
    // the common case. A slow tool can keep a question pending for longer.
    pub(super) async fn watch(
        &self,
        client: VaporClient,
        session: String,
        mut works: watch::Receiver<Activity>,
    ) {
        let mut seen = std::collections::HashSet::new();
        let mut empty = 4;
        loop {
            let active = *works.borrow_and_update();
            let Some(delay) = poll_delay(active, empty) else {
                if works.changed().await.is_err() {
                    return;
                }
                empty = 0;
                continue;
            };
            tokio::select! {
                _=sleep(delay)=>{},
                changed=works.changed()=>{
                    if changed.is_err(){return;}
                    empty=0;
                    continue;
                }
            }
            empty = (empty + 1).min(4);
            if client.session_token_for(&session).is_none() {
                continue;
            }
            for kind in ["permission", "form"] {
                let Some(Value::Array(items)) = self.request(kind, None).await else {
                    continue;
                };
                // Prune completed identities only after the client reports
                // their absence. Never evict a pending, unconfirmed POST.
                seen.retain(|path: &String| {
                    !path.starts_with(kind)
                        || items.iter().any(|item| {
                            item["id"].as_str() == path.split_once('/').map(|(_, id)| id)
                        })
                });
                for item in items.iter().take(8) {
                    let Some(path) = pending(&self.conversation, kind, item) else {
                        continue;
                    };
                    if seen.contains(&path) || !self.current(&path, item).await {
                        continue;
                    }
                    let delivery = self.relay(&client, &session, &path, item).await;
                    if delivery != Delivery::Unsent {
                        seen.insert(path);
                        empty = 0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [work.request]
    #[test]
    fn only_message_history_can_exceed_the_form_limit() {
        let session = "ses_aaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(
            session_request(session, ""),
            (format!("/api/session/{session}"), 128 * 1024)
        );
        assert_eq!(
            session_request(session, "model"),
            (format!("/api/session/{session}/model"), 128 * 1024)
        );
        let (path, limit) = session_request(session, MESSAGES);
        assert_eq!(path, format!("/api/session/{session}/{MESSAGES}"));
        let page = format!(r#"{{"data":[{{"text":"{}"}}]}}"#, "x".repeat(128 * 1024));
        assert!(page.len() <= limit);
        assert_eq!(limit, 2 * 1024 * 1024);
        for route in [
            "form",
            "permission",
            "form/reply",
            "message",
            "message?limit=32",
        ] {
            let (_, limit) = session_request(session, route);
            assert_eq!(limit, 128 * 1024);
            assert!(page.len() > limit);
        }
    }

    // [prompt.choice]
    #[tokio::test(start_paused = true)]
    async fn the_first_prompt_waits_for_the_selected_provider_and_model() {
        let mut defaults = [
            None,
            Some(json!({"providerID":"opencode","id":"big-pickle"})),
            Some(json!({"providerID":"ollama","id":"lab/model"})),
            Some(json!({"providerID":"openrouter","id":"lab/other"})),
            Some(json!({"providerID":"openrouter","id":"lab/model"})),
        ]
        .into_iter();
        wait_for_model("openrouter", "lab/model", || {
            std::future::ready(defaults.next().unwrap())
        })
        .await
        .unwrap();
        assert_eq!(defaults.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_model_or_a_stalled_server_stops_the_launch() {
        let malformed = || std::future::ready(Some(json!({"providerID":"ollama","id":1})));
        assert!(wait_for_model("ollama", "1", malformed).await.is_err());
        assert!(
            wait_for_model("ollama", "local:1", std::future::pending)
                .await
                .is_err()
        );
    }

    #[test]
    fn late_questions_and_unsent_forms_are_polled_while_the_tool_is_running() {
        for state in [
            Activity::Starting,
            Activity::Idle,
            Activity::Failed("Stopped"),
        ] {
            assert_eq!(poll_delay(state, 4), None);
        }
        assert_eq!(poll_delay(Activity::Failed("Stopped"), 0), None);
        let retrying = Activity::Retrying {
            reason: "Try again",
            until: tokio::time::Instant::now() + Duration::from_secs(2),
        };
        assert_eq!(poll_delay(retrying, 0), None);
        assert_eq!(poll_delay(retrying, 4), None);
        assert_eq!(
            poll_delay(Activity::Working, 4),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            poll_delay(Activity::Working, 0),
            Some(Duration::from_millis(650))
        );
    }

    // [queue.first] [queue.unsure]
    #[test]
    fn every_open_code_question_keeps_its_words_and_respects_private_markers() {
        // scripts/opencode-protocol.py compares both providers with this form.
        let example: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/opencode-question.json"
        )))
        .unwrap();
        assert_eq!(
            example["version"],
            crate::command::opencode::install::VERSION,
            "Replay scripts/opencode-protocol.py with the new OpenCode version"
        );
        let item = &example["form"];
        let session = item["sessionID"].as_str().unwrap();
        assert!(pending(session, "form", item).is_some());
        let prompts = fields(item).unwrap();
        assert_eq!(
            prompts[0].prompt,
            "Format · 1 of 2\nWhich format?\n\nPNG\nUse PNG\n\nSVG\nUse SVG"
        );
        assert!(!prompts[0].many);
        assert_eq!(
            prompts[1].prompt,
            "Target · 2 of 2\nWhich targets?\n\nPhone\nUse Phone\n\nTablet\nUse Tablet"
        );
        assert!(prompts[1].many);
        let mut wrapped = item.clone();
        wrapped["fields"][0]["title"] = json!("Build\nformat");
        wrapped["fields"][0]["description"] = json!("\nWhich format?\n\nChoose one.");
        let first = &fields(&wrapped).unwrap()[0].prompt;
        assert!(
            first.starts_with("Build format · 1 of 2\nWhich format?\n\nChoose one."),
            "{first}"
        );
        for path in [
            "",
            "/metadata",
            "/metadata/tool",
            "/fields/1",
            "/fields/1/options/0",
        ] {
            let mut hidden = item.clone();
            hidden.pointer_mut(path).unwrap()["hidden"] = json!(true);
            assert!(pending(session, "form", &hidden).is_none(), "{path}");
        }
    }

    #[test]
    fn only_the_same_conversations_question_can_be_answered() {
        let session = "ses_aaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut item = json!({"id":"frm_2b565b3020025RQg7rqOhnmVuF","sessionID":session,
            "metadata":{"kind":"question","tool":{"id":"call_1"}},
            "fields":[{"key":"q0","title":"Targets","description":"Which targets?","type":"multiselect",
                "options":[{"label":"Phone","value":"Phone","description":"The phone"}],"custom":true}]});
        assert!(pending(session, "form", &item).is_some());
        assert!(fields(&item).unwrap()[0].many);
        assert!(pending("another", "form", &item).is_none());
        item["fields"][0]["hidden"] = json!(true);
        assert!(pending(session, "form", &item).is_none());
        let mut permit = json!({"id":"per_2b565b09e001x047haF2kFZ4yq","sessionID":session,"action":"question","resources":["*"],"source":{"type":"tool","id":"call_test"}});
        assert!(pending(session, "permission", &permit).is_some());
        permit["action"] = json!("shell");
        assert!(pending(session, "permission", &permit).is_none());
        for bad in [
            "file:///tmp/socket",
            "http://127.0.0.1:80/a",
            "http://127.0.0.1:0",
            "https://example.com",
        ] {
            assert!(address(json!({"url":bad}).to_string().as_bytes()).is_none());
        }
    }

    // [sessions.reopen] An approved replacement may only change an idle
    // conversation in this folder, on the same source.
    #[test]
    fn resume_checks_the_session_before_changing_its_model() {
        let mut row = json!({"id":"ses_here","location":{"directory":"/work"},
            "time":{"idle":42,"busy":21},
            "model":{"providerID":"openrouter","id":"old/model"}});
        let check = |row: &Value| resume_model(row, "ses_here", "/work", "openrouter", "new/model");
        assert_eq!(check(&row), Some(false));
        row["time"]["busy"] = json!(50);
        assert_eq!(check(&row), None);
        row["time"]["idle"] = json!(60);
        row["model"]["id"] = json!("new/model");
        assert_eq!(check(&row), Some(true));
        for (key, value) in [
            ("id", json!("ses_elsewhere")),
            ("parentID", json!("ses_parent")),
            ("location", json!({"directory":"/elsewhere"})),
            ("model", json!({"providerID":"ollama","id":"new/model"})),
            ("model", json!({})),
        ] {
            let mut changed = row.clone();
            changed[key] = value;
            assert_eq!(check(&changed), None);
        }
    }
}
