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
    wallet::{Wallet, now},
};
use crate::command::{FileLock, connection_session::check_unbound};
mod forms;
pub mod summary;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::FutureExt;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header,
};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
    task::JoinSet,
    time::timeout,
};
use vapor_os::{peer, secrets::openrouter::Login};
use vapor_providers::opencode::{
    allowance::{EXHAUSTED, Ledger, PAUSED, PENDING, Usd},
    request::{INVALID, Prompt, Review},
    routing::{Catalog, Offer},
    usage::{Balance, LOCAL, Stream, Usage},
};

const REFUSED: &str = "Only the OpenCode process started by Vapor can use this session.";
const DUPLICATE: &str =
    "Vapor stopped a repeated request. Review vapor opencode usage before retrying.";
const START: &str = "Could not start the private OpenCode connection.";

pub(super) struct Cloud {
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
        for wait_ms in [0_u64, 250, 500] {
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            let Ok(receipt) = self.router.generation(&self.login, id).await else {
                continue;
            };
            if let Some(charge) = vapor_providers::opencode::usage::recovery_charge(
                &receipt,
                id,
                &hold.model,
                hold.canonical.as_deref().unwrap_or(&hold.model),
            ) {
                self.wallet
                    .update(|ledger| ledger.settle(hold.number, charge, false))?;
                return Ok(());
            }
        }
        Ok(())
    }

    async fn reserve(&self, model: &str) -> Result<Debit, &'static str> {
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
        self.wallet.update(|ledger| {
            ready(ledger, self.login.id())?;
            let funds = available(ledger, usage, balance);
            let offer = eligible.affordable(model, funds).ok_or(EXHAUSTED)?;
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

    fn settle_charge(&self, charge: Usd) -> Result<(), &'static str> {
        self.wallet
            .update(|ledger| ledger.settle(self.number, charge, false))?;
        if charge > self.offer.maximum {
            return Err(PAUSED);
        }
        Ok(())
    }

    async fn settle(&self, stream: &Stream, cloud: Option<&Cloud>) -> Result<(), &'static str> {
        let inline = if stream.ended() {
            stream.receipt()
        } else {
            stream.finished_receipt()
        };
        if let Some(charge) = inline {
            return self.settle_charge(charge);
        }
        // When a stream finishes cleanly without an inline usage.cost chunk,
        // fetch the generation receipt before failing the completed turn.
        if stream.has_finished()
            && let (Some(cloud), Some(id)) = (cloud, stream.generation.as_deref())
        {
            for wait_ms in [0_u64, 200, 400] {
                if wait_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                }
                if let Ok(receipt) = cloud.router.generation(&cloud.login, id).await
                    && let Some(charge) = vapor_providers::opencode::usage::recovery_charge(
                        &receipt,
                        id,
                        &self.offer.id,
                        &self.offer.canonical,
                    )
                {
                    return self.settle_charge(charge);
                }
            }
        }
        Err(PENDING)
    }
}

/// A request to the model and its answer. When the answer ends with a call to a tool, OpenCode
/// runs that and asks again.
struct Turn {
    works: watch::Sender<bool>,
    goes_on: bool,
}

impl Turn {
    fn begin(works: &watch::Sender<bool>) -> Self {
        works.send_replace(true);
        Self {
            works: works.clone(),
            goes_on: false,
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.works.send_replace(self.goes_on);
    }
}

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

async fn relay(
    mut source: Incoming,
    tx: &mpsc::Sender<Bytes>,
    session: &Session,
    debit: Option<&Debit>,
    turn: &mut Turn,
) -> Result<(), &'static str> {
    let mut stream = Stream::default();
    let mut stopped = None;
    let interrupted = if debit.is_some() { PENDING } else { LOCAL };
    let model = debit.map_or_else(|| session.target.model(), |d| d.offer.id.as_str());
    let review = session.target.review();
    let automation = session.policy.automation;
    let cloud = match &session.target {
        Target::Cloud(cloud) => Some(cloud),
        Target::Local(_) => None,
    };
    while let Some(frame) = timeout(STREAM_IDLE_TIMEOUT, source.frame())
        .await
        .map_err(|_| interrupted)?
    {
        let Ok(data) = frame.map_err(|_| interrupted)?.into_data() else {
            continue;
        };
        let fresh = stream.generation.is_none();
        let events = match debit {
            Some(d) => stream.push(&data, &d.offer),
            None => stream.local(&data, model),
        };
        // Save the ID before forwarding even the first byte. If delivery is
        // interrupted, a later usage check can reconcile this exact generation.
        if fresh && let (Some(d), Some(id)) = (debit, stream.generation.as_deref()) {
            d.generation(id)?;
        }
        for mut value in events? {
            // Stop sending deltas immediately, then drain the same
            // generation to account for its final receipt.
            if stopped.is_some() {
                continue;
            }
            if let Err(reason) = review.check_delta_with(&value, automation.continue_turns) {
                stopped = Some(reason);
                continue;
            }
            let finish = &value["choices"][0]["finish_reason"];
            turn.goes_on |=
                finish == "tool_calls" || (automation.continue_turns && finish == "length");
            value["model"] = Value::from(model);
            tx.send(Bytes::from(format!("data: {value}\n\n")))
                .await
                .map_err(|_| interrupted)?;
        }
        if stream.ended() {
            if let Some(d) = debit {
                d.settle(&stream, cloud).await?;
            }
            if let Some(reason) = stopped {
                return Err(reason);
            }
            let _ = tx.send(Bytes::from_static(b"data: [DONE]\n\n")).await;
            return Ok(());
        }
    }
    if let Some(d) = debit
        && stream.has_finished()
    {
        d.settle(&stream, cloud).await?;
        if let Some(reason) = stopped {
            return Err(reason);
        }
        let _ = tx.send(Bytes::from_static(b"data: [DONE]\n\n")).await;
        return Ok(());
    }
    Err(interrupted)
}

fn response(status: StatusCode, value: Value) -> Answer {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(value.to_string())).boxed_unsync())
        .expect("constant JSON response")
}

fn stream(source: Incoming, session: Arc<Session>, debit: Option<Debit>, mut turn: Turn) -> Answer {
    let (tx, rx) = mpsc::channel::<Bytes>(8);
    tokio::spawn(async move {
        let failed = tokio::select! {
            () = tx.closed() => true,
            result = relay(source, &tx, &session, debit.as_ref(), &mut turn) => {
                if let Err(reason) = result {
                    let error = json!({"error":{"message":reason,"code":400}});
                    let event = format!("data: {error}\n\ndata: [DONE]\n\n");
                    let _ = tx.send(Bytes::from(event)).await;
                }
                result.is_err()
            }
        };
        turn.goes_on &= !failed;
        drop(turn);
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
    last_paid: Mutex<Option<[u8; 32]>>,
    /// Whether the model is at work.
    works: watch::Sender<bool>,
    /// The model of the last request accepted by the provider.
    selected: watch::Sender<String>,
    /// The person's first request.
    asked: watch::Sender<Option<String>>,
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
        let bytes = api::bounded(request.into_body(), 16 * 1024 * 1024)
            .await
            .map_err(|_| INVALID)?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        let review = self.target.review();
        let model = match &self.target {
            Target::Cloud(cloud) => cloud
                .offers()
                .find(|offer| raw["model"] == offer.id)
                .map(|offer| offer.id.as_str())
                .ok_or(INVALID)?,
            Target::Local(_) => self.target.model(),
        };
        let prompt = Prompt::parse(raw, model, review)?;
        self.asked.send_if_modified(|asked| {
            let first = asked.is_none();
            if first {
                *asked = Some(prompt.text.clone());
            }
            first
        });
        let turn = Turn::begin(&self.works);
        let (upstream, debit) = match &self.target {
            Target::Cloud(cloud) => {
                let d = cloud.reserve(model).await?;
                let mut body = prompt.body(model, Some(&d.offer));
                let hash = digest(
                    &SHA256,
                    &serde_json::to_vec(&body["messages"]).map_err(|_| REFUSED)?,
                );
                let key: [u8; 32] = hash.as_ref().try_into().expect("SHA256 length");
                let data = serde_json::to_vec(&body.take()).map_err(|_| REFUSED)?;
                if !self.client.owns(source) {
                    d.wallet.update(|l| l.reject(d.number))?;
                    return Err(REFUSED);
                }
                // The debit owns the single-flight lock until the response
                // settles. Keep ambiguous sends protected from client retries.
                let previous = {
                    let mut last = self.last_paid.lock().map_err(|_| REFUSED)?;
                    if last.as_ref() == Some(&key) {
                        d.wallet.update(|l| l.reject(d.number))?;
                        return Err(DUPLICATE);
                    }
                    last.replace(key)
                };
                let result = cloud
                    .router
                    .chat_interactive(&cloud.login, data.into())
                    .await
                    .map_err(|_| PENDING)?;
                let status = result.status();
                if status != StatusCode::OK {
                    if matches!(
                        status.as_u16(),
                        400 | 401 | 402 | 403 | 404 | 413 | 422 | 429
                    ) {
                        d.wallet.update(|l| l.reject(d.number))?;
                        *self.last_paid.lock().map_err(|_| REFUSED)? = previous;
                        return Err(api::problem(status));
                    }
                    return Err(PENDING);
                }
                (result, Some(d))
            }
            Target::Local(device) => {
                super::local::recheck(device).await?;
                let data = serde_json::to_vec(&device.request(prompt)).map_err(|_| REFUSED)?;
                let result = api::ollama("/v1/chat/completions", Some(data.into())).await?;
                if result.status() != StatusCode::OK {
                    return Err(super::local::rejection(result).await);
                }
                (result, None)
            }
        };
        if !upstream
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            return Err(if debit.is_some() { PENDING } else { LOCAL });
        }
        self.selected.send_if_modified(|last| {
            if last == model {
                return false;
            }
            model.clone_into(last);
            true
        });
        Ok(stream(upstream.into_body(), self.clone(), debit, turn))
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
    child: tokio::process::Child,
    forms: Option<forms::Server>,
    listener: TcpListener,
    session: Arc<Session>,
}

impl Running {
    pub(super) fn questions(
        &self,
        client: crate::VaporClient,
        session: String,
    ) -> impl Future<Output = ()> + use<> {
        let endpoint = self.forms.as_ref().map(forms::Server::endpoint);
        let works = self.works();
        async move {
            if let Some(endpoint) = endpoint {
                endpoint.watch(client, session, works).await;
            }
        }
    }
    pub(super) fn is_local(&self) -> bool {
        matches!(&self.session.target, Target::Local(_))
    }

    pub(super) fn policy(&self) -> SessionPolicy {
        self.session.policy
    }

    /// Follows whether the model is at work.
    pub(super) fn works(&self) -> watch::Receiver<bool> {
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

fn spawn_tui(home: &Path, cmd: Command) -> Result<tokio::process::Child, String> {
    // The folder can acquire a binding while the server loads the model.
    check_unbound(home, None, &[])?;
    tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Could not start OpenCode. Run vapor opencode install.".into())
}

pub(super) async fn start(
    home: &Path,
    profile: Profile,
    target: Target,
    policy: SessionPolicy,
) -> Result<Running, String> {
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
        last_paid: Mutex::new(None),
        works: watch::Sender::new(false),
        asked: watch::Sender::default(),
    });
    Ok(Running {
        child,
        forms,
        listener,
        session,
    })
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
