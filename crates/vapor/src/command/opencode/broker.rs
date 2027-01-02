// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! One broker per supervised PTY. Scope the listener to one client lifetime,
//! one selected source, and the models the person approved. The only
//! upstream credential stays in this process.

use super::{
    Profile, SessionPolicy,
    api::{self, Router},
    local::Device,
    login,
    loopback::{self, Answer},
    wallet::{self, Wallet, now},
};
use crate::command::connection_session::check_unbound;
use vapor_providers::opencode::wallet::FileLock;
mod answers;
mod forms;
mod recovery;
pub(super) use recovery::Activity;
use recovery::{Failure, History, Turn};
pub mod summary;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::FutureExt;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header,
};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc, watch},
    task::JoinSet,
    time::timeout,
};
use vapor_os::{peer, secrets::openrouter::Login};
use vapor_providers::opencode::{
    allowance::{EXHAUSTED, Ledger, PAUSED, PENDING, Usd},
    request::{INVALID, Prompt, Review},
    routing::{Catalog, Offer},
    usage::{self, Balance, LOCAL, Recovered, Stream, Usage},
};

const REFUSED: &str = "Only the OpenCode process started by Vapor can use this session.";
const DUPLICATE: &str =
    "Vapor stopped a repeated request. Review vapor opencode usage before retrying.";
const START: &str = "Could not start the private OpenCode connection.";

pub(super) struct Cloud {
    pub fallback: Option<super::fallback::Limits>,
    pub router: Router,
    pub wallet: Wallet,
    pub login: Login,
    pub catalog: Catalog,
    pub model: String,
    pub switches: Vec<String>,
    pub zdr: bool,
}

pub(super) enum Target {
    Cloud(Cloud),
    Local(Device),
}

impl Target {
    pub(super) fn provider(&self) -> &'static str {
        match self {
            Self::Cloud(_) => "openrouter",
            Self::Local(_) => "ollama",
        }
    }

    pub(super) fn model(&self) -> &str {
        match self {
            Self::Cloud(cloud) => &cloud.model,
            Self::Local(device) => &device.weights.id,
        }
    }

    pub(super) fn review(&self) -> Review {
        match self {
            Self::Local(device) => device.review,
            Self::Cloud(cloud) => cloud.catalog.review(&cloud.model),
        }
    }

    fn discovery(&self, method: &Method, path: &str) -> Option<Value> {
        match self {
            Self::Cloud(cloud)
                if *method == Method::GET
                    && matches!(
                        path,
                        "/api/v1/models/user?output_modalities=all" | "/api/v1/models/user"
                    ) =>
            {
                let data: Vec<_> = cloud.offers().map(|offer| json!({"id":offer.id})).collect();
                Some(json!({"data": data}))
            }
            Self::Local(device) if *method == Method::GET && path == "/api/tags" => {
                Some(device.tags())
            }
            Self::Local(device) if *method == Method::POST && path == "/api/show" => {
                Some(device.show())
            }
            _ => None,
        }
    }
}

pub(super) fn available(ledger: &Ledger, usage: Usage, balance: Option<Balance>) -> Usd {
    let cash = balance.map_or(Usd::MAX, |b| b.purchased);
    cash.min(usage.remaining.unwrap_or(Usd::MAX))
        .min(ledger.remaining(usage.weekly).unwrap_or(Usd::MAX))
}

pub(super) fn ready(ledger: &Ledger, id: &str) -> Result<(), &'static str> {
    if ledger.connection.as_deref() != Some(id) {
        return Err("OpenRouter sign-in changed. Start a new session.");
    }
    if ledger.pending.is_some() {
        return Err(PENDING);
    }
    if ledger.paused {
        return Err(PAUSED);
    }
    Ok(())
}

struct Debit {
    wallet: Wallet,
    number: u64,
    offer: Offer,
    _exclusive: FileLock,
}

impl Cloud {
    pub(super) fn offers(&self) -> impl Iterator<Item = &Offer> {
        std::iter::once(&self.model)
            .chain(&self.switches)
            .filter_map(|id| self.catalog.get(id))
    }

    /// Settle a prior interrupted generation if OpenRouter already has a final
    /// receipt for it, so one dropped stream does not wedge the live session.
    async fn reconcile(&self) -> Result<(), &'static str> {
        let current = self.wallet.read()?;
        if current.connection.as_deref() != Some(self.login.id()) || current.paused {
            return Ok(());
        }
        let Some(hold) = current.pending.as_ref() else {
            return Ok(());
        };
        let Some(id) = hold.generation.as_deref() else {
            return Ok(());
        };
        if let Some(receipt) = self
            .receipt(
                id,
                &hold.model,
                hold.canonical.as_deref().unwrap_or(&hold.model),
            )
            .await
        {
            self.wallet
                .update(|ledger| ledger.settle(hold.number, receipt.charge, false))?;
        }
        Ok(())
    }

    // OpenRouter can return 404 for several seconds after a stream ends.
    // Bound the whole wait, including HTTP timeouts, while holding the wallet.
    async fn receipt(&self, id: &str, model: &str, canonical: &str) -> Option<Recovered> {
        timeout(Duration::from_secs(20), async {
            for ms in [0, 250, 750, 1500, 3000, 5000] {
                if ms != 0 && matches!(self.router, Router::OpenRouter) {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                match self.router.generation(&self.login, id).await {
                    Ok(data) => {
                        if let Some(total) = usage::recovered(&data, id, model, canonical) {
                            return Some(total);
                        }
                    }
                    Err(api::DENIED | api::INVALID) => break,
                    Err(_) => {}
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
    }

    async fn reserve(&self, model: &str, first_request: bool) -> Result<Debit, &'static str> {
        let exclusive = self.wallet.exclusive()?;
        self.reconcile().await?;
        ready(&self.wallet.read()?, self.login.id())?;
        let (usage, balance, current) = tokio::try_join!(
            self.router.usage(&self.login),
            self.router.balance(&self.login),
            self.router.catalog(&self.login, self.zdr)
        )?;
        let eligible = current.within_selection(&self.catalog);
        if eligible.get(model).is_none() {
            return Err(
                "The model selection or prices changed. Start OpenCode again to review them.",
            );
        }
        // [limit.other-client] Loading OpenCode and refreshing prices can
        // outlast a subscription limit. Check after both waits. A rejected
        // or unsent first request leaves last_paid empty for the next try.
        if first_request && let Some(check) = &self.fallback {
            check().await.map_err(
                |_| "Paid fallback stopped. Check subscription usage and switching settings.",
            )?;
        }
        self.wallet.update(|ledger| {
            ready(ledger, self.login.id())?;
            let funds = available(ledger, usage, balance);
            let offer = eligible.affordable(model, funds).ok_or(EXHAUSTED)?;
            // [limit.other-client] Removing the cap or turning off fallback applies
            // to the next request, including retries in a running session.
            if self.fallback.is_some() && (!ledger.may_fallback() || !offer.allows_fallback()) {
                return Err("Paid fallback is unavailable. Check the weekly limit in Settings.");
            }
            let number = ledger.reserve(
                self.login.id(),
                &offer.id,
                offer.maximum,
                funds,
                usage.weekly,
                now()?,
            )?;
            ledger.hold(number)?.canonical = Some(offer.canonical.clone());
            Ok(Debit {
                wallet: self.wallet.clone(),
                number,
                offer: offer.clone(),
                _exclusive: exclusive,
            })
        })
    }
}

impl Debit {
    fn generation(&self, id: &str) -> Result<(), &'static str> {
        self.wallet.update(|ledger| {
            if ledger.last.as_ref().and_then(|r| r.generation.as_deref()) == Some(id) {
                return Err(PENDING);
            }
            let hold = ledger.hold(self.number)?;
            if hold.generation.is_some() {
                return Err(PENDING);
            }
            hold.generation = Some(id.into());
            Ok(())
        })
    }

    // The first body frame may never arrive. Bind it to the same ID as
    // the response header before exposing any model output.
    fn decoder(&self, headers: &hyper::HeaderMap) -> Result<Stream, &'static str> {
        let mut stream = Stream::default();
        let mut ids = headers.get_all("x-generation-id").iter();
        if let Some(value) = ids.next() {
            let id = value.to_str().map_err(|_| PENDING)?;
            if ids.next().is_some() || !usage::valid_generation(id) {
                return Err(PENDING);
            }
            self.generation(id)?;
            stream.generation = Some(id.into());
        }
        Ok(stream)
    }

    fn push(&self, stream: &mut Stream, bytes: &[u8]) -> Result<Vec<Value>, &'static str> {
        let recorded = stream.generation.is_some();
        let events = stream.push(bytes, &self.offer);
        match (recorded, stream.generation.as_deref()) {
            (false, Some(id)) => self.generation(id)?,
            (true, None) => {
                // The body contradicted a saved ID. Leave the full hold for
                // manual review, including after restart or a usage refresh.
                self.wallet.update(|ledger| {
                    ledger.hold(self.number)?.generation = None;
                    Ok(())
                })?;
                return Err(PENDING);
            }
            _ => {}
        }
        events
    }

    async fn rejection(&self, response: Response<Incoming>) -> Result<Failure, &'static str> {
        let status = response.status();
        if response.headers().contains_key("x-generation-id") {
            return Err(PENDING);
        }
        let reason = api::problem(status);
        let failure = match status.as_u16() {
            400 | 401 | 402 | 403 | 404 | 413 | 422 => reason.into(),
            429 | 503 => {
                // A proxy can lose an accepted POST. Only an explicit refusal
                // without evidence of a generation can authorize another POST.
                let failure = Failure::rejected(reason, response.headers());
                let body = api::bounded(response.into_body(), 64 * 1024)
                    .await
                    .map_err(|_| PENDING)?;
                let error: Value = serde_json::from_slice(&body).map_err(|_| PENDING)?;
                if error["error"]["code"] != status.as_u16()
                    || !error["id"].is_null()
                    || !error["usage"].is_null()
                {
                    return Err(PENDING);
                }
                failure
            }
            _ => return Err(PENDING),
        };
        self.wallet.update(|l| l.reject(self.number))?;
        Ok(failure)
    }

    fn settle_charge(&self, charge: Usd) -> Result<(), &'static str> {
        self.wallet
            .update(|ledger| ledger.settle(self.number, charge, false))?;
        if charge > self.offer.maximum {
            return Err(PAUSED);
        }
        Ok(())
    }

    async fn settle(&self, stream: &Stream, cloud: Option<&Cloud>) -> Result<(), &'static str> {
        if let Some(charge) = stream.finished_receipt() {
            return self.settle_charge(charge);
        }
        if let (Some(cloud), Some(id)) = (cloud, stream.generation.as_deref())
            && let Some(receipt) = cloud
                .receipt(id, &self.offer.id, &self.offer.canonical)
                .await
        {
            self.settle_charge(receipt.charge)?;
            if receipt.confirms(stream) {
                return Ok(());
            }
            return Err(recovery::INTERRUPTED);
        }
        Err(PENDING)
    }
}

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_TOOL_BYTES: usize = 8 * 1024 * 1024;

struct Upstream {
    interruption: Failure,
    body: Incoming,
    decoder: Stream,
    debit: Option<Debit>,
}

async fn relay(
    upstream: Upstream,
    tx: &mpsc::Sender<Bytes>,
    session: &Session,
) -> Result<(Activity, Option<String>), Failure> {
    let Upstream {
        interruption,
        mut body,
        decoder: mut stream,
        debit,
    } = upstream;
    let mut stopped = None;
    let mut next = Activity::Idle;
    let mut answered = false;
    let mut tool_finish = false;
    let mut tools = Vec::new();
    let model = debit
        .as_ref()
        .map_or_else(|| session.target.model(), |d| d.offer.id.as_str());
    let review = session.target.review();
    let mut deadline = tokio::time::Instant::now() + STREAM_IDLE_TIMEOUT;
    'read: loop {
        let frame = tokio::select! {
            biased;
            () = tx.closed() => break,
            frame = tokio::time::timeout_at(deadline, body.frame()) => frame,
        };
        let Ok(Some(Ok(frame))) = frame else { break };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        let events = match &debit {
            Some(d) => d.push(&mut stream, &data),
            None => stream.local(&data, model),
        };
        for mut value in events? {
            // Keepalive comments cannot keep a stalled generation alive.
            deadline = tokio::time::Instant::now() + STREAM_IDLE_TIMEOUT;
            if stopped.is_some() {
                continue;
            }
            let choice = &value["choices"][0];
            let finish = &choice["finish_reason"];
            let continues = finish == "length" && session.continues();
            if let Err(reason) = review.check_delta_with(&value, continues) {
                stopped = Some(reason);
                continue;
            }
            answered |= finish == "stop";
            tool_finish |= finish == "tool_calls";
            if tool_finish || continues {
                next = Activity::Working;
            }
            if finish == "error" || finish == "content_filter" {
                stopped = Some(recovery::INTERRUPTED);
                continue;
            }
            let stage = !tools.is_empty()
                || choice["delta"]["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty());
            value["model"] = Value::from(model);
            let event = format!("data: {value}\n\n");
            // Text streams as it arrives. Never give OpenCode a tool from
            // an attempt that can be retried, including partial arguments.
            if stage {
                if tools.len().saturating_add(event.len()) > MAX_TOOL_BYTES {
                    stopped = Some(INVALID);
                    continue;
                }
                tools.extend_from_slice(event.as_bytes());
            } else if tx.send(Bytes::from(event)).await.is_err() {
                break 'read;
            }
        }
        if stream.ended() || stream.temporary_error() {
            break;
        }
    }
    // Close a stalled upstream before requesting its terminal receipt.
    // An explicit [DONE] without a finish reason is a protocol violation.
    drop(body);
    if tx.is_closed() {
        // A cancelled tool must never restart. Keep an unknown debit on hold.
        if let (Some(d), Target::Cloud(cloud)) = (&debit, &session.target) {
            d.settle(&stream, Some(cloud)).await?;
        }
        return Ok((Activity::Idle, None));
    }
    let finished = stream.has_finished();
    if stream.ended() && !finished {
        return Err((if debit.is_some() { PENDING } else { LOCAL }).into());
    }
    if let (Some(d), Target::Cloud(cloud)) = (&debit, &session.target) {
        d.settle(&stream, Some(cloud)).await?;
    }
    if let Some(reason) = stopped {
        return Err(reason.into());
    }
    if !finished || (debit.is_none() && !stream.ended()) {
        return Err(interruption);
    }
    if !tools.is_empty() {
        if !tool_finish {
            return Err(INVALID.into());
        }
        tx.send(Bytes::from(tools)).await.map_err(|_| REFUSED)?;
    }
    let answer = (answered && next == Activity::Idle).then(|| model.to_owned());
    Ok((next, answer))
}

fn response(status: StatusCode, value: Value) -> Answer {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(value.to_string())).boxed_unsync())
        .expect("constant JSON response")
}

fn stream(upstream: Upstream, session: Arc<Session>, mut turn: Turn) -> Answer {
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    tokio::spawn(async move {
        let started_ms = SystemTime::UNIX_EPOCH
            .elapsed()
            .ok()
            .and_then(|d| u64::try_from(d.as_millis()).ok());
        let result = relay(upstream, &tx, &session).await;
        if tx.is_closed() {
            if let Err(failure) = result
                && !matches!(failure.reason, recovery::INTERRUPTED | REFUSED)
            {
                turn.outcome = Activity::Failed(failure.reason);
            }
            drop(turn);
            return;
        }
        let (end, model) = match result {
            Ok((activity, model)) => {
                turn.outcome = activity;
                (Bytes::from_static(b"data: [DONE]\n\n"), model)
            }
            Err(failure) => {
                let code = turn.fail(&session, &failure).as_u16();
                let error = json!({"error":{"message":failure.reason,"code":code}});
                (
                    Bytes::from(format!("data: {error}\n\ndata: [DONE]\n\n")),
                    None,
                )
            }
        };
        drop(turn);
        if tx.send(end).await.is_ok()
            && let (Some(started), Some(model)) = (started_ms, model)
        {
            let _ = session.stops.send((started, model));
        }
    });
    let body = futures_util::stream::unfold(rx, |mut rx| async move {
        let chunk = rx.recv().await?;
        Some((Ok::<_, Infallible>(Frame::data(chunk)), rx))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .body(StreamBody::new(body).boxed_unsync())
        .expect("constant event stream response")
}

struct Client {
    launcher: u32,
    birth: String,
    child: Mutex<Option<(u32, String)>>,
    authorization: String,
    address: SocketAddr,
}

impl Client {
    fn new(launcher: u32, token: &str, address: SocketAddr) -> Result<Self, &'static str> {
        Ok(Self {
            launcher,
            birth: peer::process_birth(launcher).ok_or(START)?,
            child: Mutex::new(None),
            authorization: format!("Bearer {token}"),
            address,
        })
    }

    fn headers<B>(&self, request: &Request<B>) -> bool {
        let h = request.headers();
        request.uri().authority().is_none()
            && !h.contains_key(header::ORIGIN)
            && h.get_all(header::HOST).iter().count() == 1
            && h[header::HOST].as_bytes() == self.address.to_string().as_bytes()
            && h.get_all(header::AUTHORIZATION).iter().count() == 1
            && h[header::AUTHORIZATION].as_bytes() == self.authorization.as_bytes()
    }

    fn owns(&self, source: SocketAddr) -> bool {
        if peer::process_birth(self.launcher).as_deref() != Some(&self.birth) {
            return false;
        }
        let Ok(mut worker) = self.child.lock() else {
            return false;
        };
        if let Some((pid, birth)) = &*worker {
            return peer::process_birth(*pid).as_ref() == Some(birth)
                && peer::owns_loopback_connection(*pid, source, self.address);
        }
        // Check the known process directly. A system-wide port lookup can
        // also see a transient copy of a descriptor during a concurrent fork.
        if peer::owns_loopback_connection(self.launcher, source, self.address) {
            *worker = Some((self.launcher, self.birth.clone()));
            return true;
        }
        // In OpenCode --standalone the provider may run in the launcher's
        // immediate worker. A shell launched from that worker cannot replace it.
        let Some(pid) = peer::loopback_client_pid(self.address, source) else {
            return false;
        };
        if pid != self.launcher && peer::parent_pid(pid) != Some(self.launcher) {
            return false;
        }
        let Some(birth) = peer::process_birth(pid) else {
            return false;
        };
        if !peer::owns_loopback_connection(pid, source, self.address) {
            return false;
        }
        *worker = Some((pid, birth));
        true
    }
}

struct Session {
    target: Target,
    client: Client,
    policy: SessionPolicy,
    history: Arc<tokio::sync::Mutex<History>>,
    home: Option<std::path::PathBuf>,
    /// Whether the model is at work.
    works: watch::Sender<Activity>,
    /// The model of the last request accepted by the provider.
    selected: watch::Sender<String>,
    /// The person's first request.
    asked: watch::Sender<Option<String>>,
    /// Match each successful stop to its own model even if the next request uses another.
    stops: broadcast::Sender<(u64, String)>,
}

impl Session {
    async fn request(
        self: &Arc<Self>,
        request: Request<Incoming>,
        source: SocketAddr,
    ) -> Result<Answer, &'static str> {
        if !self.client.headers(&request) || !self.client.owns(source) {
            return Err(REFUSED);
        }
        let path = request.uri().path_and_query().ok_or(REFUSED)?.as_str();
        if let Some(value) = self.target.discovery(request.method(), path) {
            return Ok(response(StatusCode::OK, value));
        }
        let endpoint = match self.target {
            Target::Cloud(_) => "/api/v1/chat/completions",
            Target::Local(_) => "/v1/chat/completions",
        };
        if request.method() != Method::POST || path != endpoint {
            return Err(REFUSED);
        }
        let (prompt, model) = api::bounded(request.into_body(), 16 * 1024 * 1024)
            .await
            .map_err(|_| INVALID)
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).map_err(|_| INVALID))
            .and_then(|raw| {
                let model = match &self.target {
                    Target::Cloud(cloud) => cloud
                        .offers()
                        .find(|offer| raw["model"] == offer.id)
                        .map(|offer| offer.id.as_str())
                        .ok_or(INVALID)?,
                    Target::Local(_) => self.target.model(),
                };
                Prompt::parse(raw, model, self.target.review()).map(|prompt| (prompt, model))
            })
            .inspect_err(|&reason| {
                if let Ok(mut history) = self.history.try_lock() {
                    history.invalidate();
                    self.works.send_replace(Activity::Failed(reason));
                }
            })?;
        self.asked.send_if_modified(|asked| {
            let first = asked.is_none();
            if first {
                *asked = Some(prompt.text.clone());
            }
            first
        });
        let mut turn = Turn::begin(self, &prompt, model).await?;
        match self.open(prompt, source, &mut turn).await {
            Ok(upstream) => Ok(stream(upstream, self.clone(), turn)),
            Err(failure) => {
                let status = turn.fail(self, &failure);
                let mut reply = response(
                    status,
                    json!({"error":{"message":failure.reason,"code":status.as_u16()}}),
                );
                if status == StatusCode::SERVICE_UNAVAILABLE
                    && let Some(delay) = failure.retry_after()
                {
                    reply
                        .headers_mut()
                        .insert(header::RETRY_AFTER, delay.into());
                }
                Ok(reply)
            }
        }
    }

    fn continues(&self) -> bool {
        self.policy.automation.continue_turns
            && super::saved_settings(self.home.as_deref())
                .continue_turns
                .unwrap_or(true)
    }

    async fn open(
        &self,
        prompt: Prompt,
        source: SocketAddr,
        turn: &mut Turn,
    ) -> Result<Upstream, Failure> {
        turn.check_retry(self)?;
        let model = turn.model.as_str();
        let (upstream, debit) = match &self.target {
            Target::Cloud(cloud) => {
                let d = cloud
                    .reserve(model, turn.history.last_paid.is_none())
                    .await
                    .map_err(Failure::unsent)?;
                let data = serde_json::to_vec(&prompt.body(&d.offer.id, Some(&d.offer)))
                    .map_err(|_| REFUSED)?;
                let check = turn
                    .check_duplicate()
                    .and_then(|()| turn.check_retry(self))
                    .and_then(|()| self.client.owns(source).then_some(()).ok_or(REFUSED));
                if let Err(reason) = check {
                    d.wallet.update(|l| l.reject(d.number))?;
                    return Err(reason.into());
                }
                let previous = turn.history.last_paid.replace(turn.key);
                let result = match cloud
                    .router
                    .chat_interactive(&cloud.login, data.into())
                    .await
                {
                    Ok(result) => result,
                    Err(api::ChatError::Uncertain) => return Err(PENDING.into()),
                    Err(api::ChatError::Unsent(reason)) => {
                        d.wallet.update(|l| l.reject(d.number))?;
                        turn.history.last_paid = previous;
                        return Err(Failure::unsent(reason));
                    }
                };
                if result.status() != StatusCode::OK {
                    let failure = d.rejection(result).await?;
                    turn.history.last_paid = previous;
                    return Err(failure);
                }
                (result, Some(d))
            }
            Target::Local(device) => {
                super::local::recheck(device)
                    .await
                    .map_err(Failure::unsent)?;
                turn.check_retry(self)?;
                if !self.client.owns(source) {
                    return Err(REFUSED.into());
                }
                let data = serde_json::to_vec(&device.request(prompt)).map_err(|_| REFUSED)?;
                let result = api::ollama("/v1/chat/completions", Some(data.into()))
                    .await
                    .map_err(Failure::unsent)?;
                if matches!(result.status().as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
                    return Err(Failure::rejected(LOCAL, result.headers()));
                }
                if result.status() != StatusCode::OK {
                    return Err(super::local::rejection(result).await.into());
                }
                (result, None)
            }
        };
        let decoder = match &debit {
            Some(d) => d.decoder(upstream.headers())?,
            None => Stream::default(),
        };
        if !upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            return Err((if debit.is_some() { PENDING } else { LOCAL }).into());
        }
        self.selected.send_if_modified(|last| {
            if last == model {
                return false;
            }
            model.clone_into(last);
            true
        });
        Ok(Upstream {
            interruption: Failure::interrupted(debit.is_some(), upstream.headers()),
            body: upstream.into_body(),
            debit,
            decoder,
        })
    }

    async fn serve(self: &Arc<Self>, socket: tokio::net::TcpStream, source: SocketAddr) {
        loopback::serve(socket, 32 * 1024, &|request| {
            async move {
                let result = self
                    .request(request, source)
                    .await
                    .unwrap_or_else(|reason| {
                        response(
                            StatusCode::BAD_REQUEST,
                            json!({"error":{"message":reason,"code":400}}),
                        )
                    });
                Ok::<_, Infallible>(result)
            }
            .boxed()
        })
        .await;
    }
}

/// Only relinquish a workspace once both the client and its broker exist.
pub(in crate::command) struct Running {
    child: crate::swap::direct::Child,
    forms: Option<forms::Server>,
    listener: TcpListener,
    session: Arc<Session>,
}

impl Running {
    pub(super) fn watch<F: Fn(vapor_proto::work::Answer)>(
        &self,
        client: crate::VaporClient,
        session: String,
        on_answer: Option<F>,
    ) -> impl Future<Output = ()> + use<F> {
        let endpoint = self.forms.as_ref().map(forms::Server::endpoint);
        let rows = self.child.rows();
        let works = self.works();
        let answers = on_answer.map(|send| (self.session.stops.subscribe(), send));
        let provider = self.session.target.provider();
        let screen = client.clone();
        let id = session.clone();
        async move {
            let pane = screen.watch_opencode_pane(id, rows.clone());
            let forms = async {
                if let Some(endpoint) = endpoint {
                    let questions = endpoint.watch(client, session, works, rows);
                    if let Some((stops, send)) = answers {
                        tokio::join!(questions, endpoint.followups(stops, provider, send));
                    } else {
                        questions.await;
                    }
                }
            };
            tokio::join!(pane, forms);
        }
    }
    pub(super) fn is_local(&self) -> bool {
        matches!(&self.session.target, Target::Local(_))
    }

    pub(super) fn policy(&self) -> SessionPolicy {
        self.session.policy
    }

    /// Follows whether the model is at work.
    pub(super) fn works(&self) -> watch::Receiver<Activity> {
        self.session.works.subscribe()
    }

    pub(super) fn selections(&self) -> watch::Receiver<String> {
        self.session.selected.subscribe()
    }

    /// Gives the person's first request, once they sent it.
    pub(super) fn asked(&self) -> watch::Receiver<Option<String>> {
        self.session.asked.subscribe()
    }
}

fn spawn_tui(home: &Path, cmd: Command) -> Result<crate::swap::direct::Child, String> {
    // The folder can acquire a binding while the server loads the model.
    check_unbound(home, None, &[])?;
    crate::swap::direct::Child::opencode(cmd)
        .map_err(|_| "Could not start OpenCode. Run vapor opencode install.".into())
}

pub(super) async fn start(
    home: &Path,
    profile: Profile,
    target: Target,
    policy: SessionPolicy,
) -> Result<Running, String> {
    prepare(home, profile, target, policy).await?.attach(home)
}

/// [limit.safe] The server must have loaded the selected model before the
/// original session gives up its terminal. Only attach can send the prompt.
pub(super) struct Prepared {
    forms: Option<forms::Server>,
    cmd: Command,
    listener: TcpListener,
    token: String,
    target: Target,
    policy: SessionPolicy,
}

pub(super) async fn prepare(
    home: &Path,
    profile: Profile,
    target: Target,
    policy: SessionPolicy,
) -> Result<Prepared, String> {
    check_unbound(home, None, &[])?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| START)?;
    let address = listener.local_addr().map_err(|_| START)?;
    let token = URL_SAFE_NO_PAD.encode(login::random::<32>()?);
    let (forms, cmd) = if let Some(conversation) = &profile.conversation {
        let make = || profile.configured(&target, address, &token, policy.automation);
        let mut server = forms::Server::start(make(), &conversation.id).await?;
        let mut tui = make();
        server.connect(&mut tui, &target).await?;
        if conversation.resumed {
            check_unbound(home, None, &[])?;
            server
                .endpoint()
                .resume(target.provider(), target.model())
                .await?;
        }
        profile.add_tui_args(&mut tui, policy.automation);
        (Some(server), tui)
    } else {
        (
            None,
            profile.launch(&target, address, &token, policy.automation),
        )
    };
    Ok(Prepared {
        forms,
        cmd,
        listener,
        token,
        target,
        policy,
    })
}

impl Prepared {
    pub(super) fn live(&mut self) -> bool {
        self.forms.as_mut().is_some_and(forms::Server::live)
    }

    pub(super) fn attach(self, home: &Path) -> Result<Running, String> {
        let Self {
            forms,
            cmd,
            listener,
            token,
            target,
            policy,
        } = self;
        let address = listener.local_addr().map_err(|_| START)?;
        let child = spawn_tui(home, cmd)?;
        let pid = forms
            .as_ref()
            .map(forms::Server::pid)
            .or_else(|| child.id())
            .ok_or(START)?;
        let client = Client::new(pid, &token, address)?;
        let session = Arc::new(Session {
            selected: watch::Sender::new(target.model().into()),
            target,
            client,
            policy,
            history: Default::default(),
            home: Some(home.to_owned()),
            works: watch::Sender::new(Activity::Starting),
            asked: watch::Sender::default(),
            stops: broadcast::Sender::new(8),
        });
        Ok(Running {
            child,
            forms,
            listener,
            session,
        })
    }
}

pub(super) async fn run(running: Running) -> Result<i32, String> {
    let Running {
        mut child,
        mut forms,
        listener,
        session,
    } = running;
    let mut handlers = JoinSet::new();
    let mut minute = tokio::time::interval(Duration::from_secs(60));
    loop {
        tokio::select! {
            _ = minute.tick() => {
                let children=child.id().into_iter().chain(forms.as_ref().map(forms::Server::pid)).collect::<Vec<_>>();
                vapor_os::process::clear_orphans(&children)
            },
            _ = async { if let Some(server)=&mut forms { server.ended().await }else{std::future::pending().await} } =>return Err("The OpenCode session server stopped.".into()),
            result = child.wait() => {
                let status = result.map_err(|_| "OpenCode stopped unexpectedly.")?;
                handlers.shutdown().await;
                if let Target::Cloud(cloud) = &session.target {
                    super::print_ledger(&cloud.wallet.read()?);
                }
                return Ok(status.code().unwrap_or(1));
            }
            socket = listener.accept(), if handlers.len() < 16 => {
                let (socket, source) = socket.map_err(|_| START)?;
                let session = session.clone();
                handlers.spawn(async move { session.serve(socket, source).await; });
            }
            _ = handlers.join_next(), if !handlers.is_empty() => (),
        }
    }
}

#[cfg(test)]
mod tests;
