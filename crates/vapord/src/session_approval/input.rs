// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exchange a person's next turn only with the enrolled process. Keep this path
//! separate from generic RPC, message and terminal interfaces.

pub(crate) mod phone;
use crate::relay::paired::input::Verified;

use super::*;
use axum::http::Uri;
use vapor_proto::{
    LeaseToken,
    selection_effects::{SelectionPresence, request_id},
    session_input::*,
};
use vapor_store::{VaporStore, selection_effects::Refusal};

// Pending keys stay in the live recipient's memory. Losing that recipient
// or receiving an ambiguous receipt cannot save a draft.
struct Candidate {
    request: String,
    epoch: u64,
    selection: vapor_library::capture::Selection,
}

impl Sessions {
    pub(crate) fn reading_choices(
        &self,
        scope: &vapor_store::reading::Scope,
        epoch: u64,
    ) -> Vec<String> {
        let Ok(sessions) = self.0.lock() else {
            return vec![];
        };
        sessions
            .values()
            .find_map(|live| {
                if scope.kind != "session"
                    || live.subject.host_id != scope.host
                    || live.subject.task_id != scope.id
                    || live.seen.elapsed() >= FRESH
                {
                    return None;
                }
                let (version, urls) = live.input.as_ref()?.choices.as_ref()?;
                (*version == epoch).then(|| urls.clone())
            })
            .unwrap_or_default()
    }
}

// A correction lives only in its current wrapper's handoff. One poll
// consumes it, including a poll that reports a dialog or a different turn.
struct Steering {
    remote: bool,
    send: SendInput,
    epoch: Option<u64>,
    started: Instant,
}

pub(super) struct Offer {
    phone: Option<Box<phone::Grant>>,
    steer_turn: Option<String>,
    steering: Option<Steering>,
    // Only IDs accepted under an active consent epoch. Abandoned offers
    // drop this memory, and a new wrapper cannot inherit their queue.
    link_epochs: Vec<(String, u64)>,
    candidate: Option<Candidate>,
    choices: Option<(u64, Vec<String>)>,
    target: Target,
    lease: LeaseToken,
    wrapper_generation: String,
    receiver: SelectionPresence,
    child_birth: String,
    idle: bool,
    last: Instant,
    waiting: bool,
    // At most one reply may be queued, at the head. Its idle window belongs
    // to this live offer. A replacement generation cannot claim its turns.
    reply: Option<String>,
    // One claim consumes one idle prompt, even if the wrapper polls again
    // before it sees the client start work. A refusal before typing releases it.
    claimed_prompt: Option<(u64, String)>,
    poll: u64,
    prompt_revision: u64,
}

// spec[impl summary.turn.automatic] spec[impl helper.headroom]
// Only the enrolled terminal can report an empty prompt. The target changes
// with the wrapper, child, or lease. A busy frame changes the prompt revision.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct IdlePrompt {
    lease: LeaseToken,
    target: Target,
    revision: u64,
    pid: u32,
}

// The status report and the prompt travel on separate connections.
// Only the initial forecast can wait for a prompt. For subsequent checks,
// losing the observed prompt must immediately invalidate the forecast.
#[derive(Default)]
pub(crate) struct PendingPrompts(Vec<watch::Receiver<bool>>);

impl PendingPrompts {
    pub(crate) async fn ready(self) -> Option<()> {
        if self.0.is_empty() {
            return None;
        }
        // The terminal allows three seconds of quiet after the last input.
        tokio::time::timeout(Duration::from_secs(4), async {
            for mut prompt in self.0 {
                // A stale offer can still have a true flag. Require an
                // update after subscription before trusting that flag.
                prompt.changed().await.ok()?;
                prompt.wait_for(|idle| *idle).await.ok()?;
            }
            Some(())
        })
        .await
        .ok()?
    }
}

impl Sessions {
    pub(crate) fn interrupt_prompt(&self, session: &str) {
        if let Ok(sessions) = self.0.lock()
            && let Some(live) = sessions.get(session)
        {
            live.prompt.send_replace(false);
        }
    }

    // The task read lock covers the task, its registration, and the prompt.
    pub(crate) fn idle_prompt(
        &self,
        state: &DaemonState,
        task: &TaskRecord,
        lease: LeaseToken,
        pending: Option<&mut PendingPrompts>,
    ) -> Option<IdlePrompt> {
        if task.state != TaskState::Idle
            || task.attention.is_some()
            || task.facets.contains_key("vapor.mission")
        {
            return None;
        }
        let (subject, pid) = binding(state, task).ok()?;
        let birth = vapor_os::peer::process_birth(pid)?;
        let sessions = self.0.lock().ok()?;
        let live = sessions.get(&subject.session_id)?;
        if !live.matches(&subject, pid, &birth) {
            return None;
        }
        if !*live.prompt.borrow() || live.input.as_ref().is_some_and(|offer| !offer.fresh()) {
            if let Some(pending) = pending {
                // The wrapper can be between approval polls because it
                // is already sending the prompt. Keep listening either way.
                pending.0.push(live.prompt.subscribe());
                live.wake.send_replace(());
            }
            return None;
        }
        let offer = live.input.as_ref()?;
        offer
            .available_for_summary(state, lease)
            .then(|| IdlePrompt {
                lease,
                target: offer.target.clone(),
                revision: offer.prompt_revision,
                pid,
            })
    }

    // Ask every terminal at once. An approval heartbeat can wake the poller,
    // but only a new authenticated input poll can confirm an idle prompt.
    pub(crate) async fn refresh_prompts(&self, prompts: &[IdlePrompt]) -> Option<()> {
        if prompts.is_empty() {
            return Some(());
        }
        let mut replies = Vec::with_capacity(prompts.len());
        {
            let sessions = self.0.lock().ok()?;
            for prompt in prompts {
                let live = sessions.get(&prompt.target.subject.session_id)?;
                if !prompt.matches(live) {
                    return None;
                }
                replies.push(live.prompt.subscribe());
                live.wake.send_replace(());
            }
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            for mut reply in replies {
                reply.changed().await.ok()?;
                if !*reply.borrow() {
                    return None;
                }
            }
            Some(())
        })
        .await
        .ok()?
    }

    pub(crate) fn while_idle<T>(
        &self,
        prompts: &[IdlePrompt],
        reserve: impl FnOnce() -> T,
    ) -> Option<T> {
        if prompts.is_empty() {
            return Some(reserve());
        }
        let sessions = self.0.lock().ok()?;
        for prompt in prompts {
            if !prompt.matches(sessions.get(&prompt.target.subject.session_id)?) {
                return None;
            }
        }
        Some(reserve())
    }
}

impl IdlePrompt {
    fn matches(&self, live: &Presence) -> bool {
        live.pid == self.pid
            && *live.prompt.borrow()
            && live.input.as_ref().is_some_and(|offer| {
                offer.lease == self.lease
                    && offer.target == self.target
                    && offer.prompt_revision == self.revision
                    && offer.idle
                    && !offer.waiting
                    && offer.steering.is_none()
            })
    }
}

pub(super) fn routes() -> Router<DaemonState> {
    let mut router = Router::new();
    if cfg!(feature = "paired-session-input") {
        for op in ["selection", "prepare", "approve", "revoke"] {
            router = router.route(&format!("/paired-session-input/{op}"), post(handle));
        }
    }
    router
        .route("/session-input/read", post(handle))
        .route("/session-input/send", post(handle))
        .route("/session-input/status", post(handle))
        .route("/session-input/cancel", post(handle))
        .route("/session-input/receive", post(handle))
        .route("/session-input/settle", post(handle))
}
fn storage(e: Refusal) -> Error {
    match e {
        Refusal::Conflict => Error::CONFLICT,
        Refusal::Unavailable => Error::NOT_FOUND,
        Refusal::Storage => Error::SERVICE_UNAVAILABLE,
    }
}
fn answer<T: serde::Serialize>(value: T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}
fn decode<T: serde::de::DeserializeOwned>(b: &Bytes) -> Result<T, Error> {
    serde_json::from_slice(b).map_err(|_| Error::BAD_REQUEST)
}

enum Action {
    Read(Subject),
    Send(SendInput, Option<String>),
    Phone(Box<phone::Command>),
    Receive(ReceiveInput, Option<Box<phone::Delivery>>),
    Settle(SettleInput),
}
async fn handle(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<Peer>>>,
    (headers, uri): (HeaderMap, Uri),
    body: Bytes,
) -> Result<Response, Error> {
    let op = uri.path().rsplit('/').next().ok_or(Error::NOT_FOUND)?;
    let peer = peer.map(|v| v.0.0);
    let writer = guard.authenticated_writer(&headers).map_err(|e| e.0)?;
    if matches!(op, "receive" | "settle") {
        if !matches!(writer, Writer::Wrapper { .. }) {
            return Err(Error::FORBIDDEN);
        }
    } else {
        if let Some(r) = crate::http::local_person_refusal(&state, &guard, &headers, peer) {
            return Ok(r);
        }
        if peer.is_none() {
            return Err(Error::FORBIDDEN);
        }
    }
    if cfg!(feature = "paired-session-input") && uri.path().contains("/paired-session-input/") {
        return phone::manage(state, op, body).await;
    }
    let proof = if cfg!(feature = "paired-session-input")
        && op == "receive"
        && let Writer::Wrapper { session } = &writer
    {
        phone::delivery_check(&state, session, &body).await
    } else {
        None
    };
    let op = op.to_owned();
    crate::blocking::run(move || {
        let db = state
            .vapor_store()
            .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
        let (wrapper, action) = match op.as_str() {
            "status" | "cancel" => {
                let key: InputKey = decode(&body)?;
                if key.subject.host_id != state.host_id().0
                    || !request_id(&key.request_id)
                    || !key.subject.valid()
                {
                    return Err(Error::BAD_REQUEST);
                }
                let receipt = db
                    .input_status(&key, DaemonState::now_secs(), op == "cancel")
                    .map_err(storage)?;
                if receipt.phase == Phase::Submitted {
                    // Settle holds this lock across the receipt commit and the
                    // optional Links write. After input_status has released the
                    // database, wait for that write attempt before returning a
                    // receipt that can trigger an immediate reading-list fetch.
                    drop(
                        state
                            .approval_controls()
                            .0
                            .lock()
                            .map_err(|_| Error::SERVICE_UNAVAILABLE)?,
                    );
                }
                return Ok(answer(receipt));
            }
            "read" => {
                let s: Subject = decode(&body)?;
                (s.session_id.clone(), Action::Read(s))
            }
            "send" => {
                let send: SendInput = decode(&body)?;
                if !valid_text(&send.text)
                    || !request_id(&send.request_id)
                    || match send.timing {
                        Timing::Steer => !send.steer_turn.as_deref().is_some_and(request_id),
                        _ => send.steer_turn.is_some(),
                    }
                {
                    return Err(Error::BAD_REQUEST);
                }
                (
                    send.target.subject.session_id.clone(),
                    Action::Send(send, None),
                )
            }
            "receive" | "settle" => {
                let Writer::Wrapper { session } = &writer else {
                    return Err(Error::FORBIDDEN);
                };
                let action = if op == "receive" {
                    let p: ReceiveInput = decode(&body)?;
                    if p.session_id != *session {
                        return Err(Error::FORBIDDEN);
                    }
                    Action::Receive(p, proof)
                } else {
                    Action::Settle(decode(&body)?)
                };
                (session.clone(), action)
            }
            _ => return Err(Error::NOT_FOUND),
        };
        let id = state
            .task_id_for_session(&wrapper)
            .ok_or(Error::NOT_FOUND)?;
        let caller = if matches!(writer, Writer::Wrapper { .. }) {
            Some(peer_pid(&state, &id, peer)?)
        } else {
            None
        };
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .ok_or(Error::FORBIDDEN)?;
        let result = dispatch(&state, &db, &id, wrapper, action, caller, bearer)?;
        if guard.authenticated_writer(&headers).ok() != Some(writer)
            || state.event_log().is_closing()
        {
            return Err(Error::FORBIDDEN);
        }
        Ok(result)
    })
    .await
    .unwrap_or(Err(Error::SERVICE_UNAVAILABLE))
}

fn dispatch(
    state: &DaemonState,
    db: &VaporStore,
    id: &str,
    wrapper: String,
    action: Action,
    caller: Option<u32>,
    bearer: &str,
) -> Result<Response, Error> {
    if state.event_log().is_closing() {
        return Err(Error::SERVICE_UNAVAILABLE);
    }
    // Lock order matches approval synchronization. Never wait for the ledger
    // while holding the task or wrapper lock.
    let ledger = state.ledger().blocking_read();
    let now = DaemonState::now_secs();
    let mut leases = ledger
        .leases()
        .filter(|l| l.session_id.0 == wrapper && l.expires_at_secs > now);
    let lease = leases.next().ok_or(Error::CONFLICT)?;
    if leases.next().is_some()
        || (&lease.host_id != state.host_id()
            && lease.host_id.0 != "local"
            && lease.host_id.0 != crate::state::local_hostname())
    {
        return Err(Error::CONFLICT);
    }
    state
        .with_approval_task(id, |task| {
            let (subject, pid) = binding(state, task)?;
            if subject.session_id != wrapper
                || caller.is_some_and(|p| p != pid)
                || task.account_id.as_ref() != Some(&lease.account_id)
                || task.provider != lease.provider
            {
                return Err(Error::CONFLICT);
            }
            let birth = vapor_os::peer::process_birth(pid).ok_or(Error::NOT_FOUND)?;
            let mut sessions = state
                .approval_controls()
                .0
                .lock()
                .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            let live = sessions
                .get_mut(&wrapper)
                .filter(|l| {
                    l.subject == subject
                        && l.pid == pid
                        && l.process_birth.as_ref() == Some(&birth)
                        && l.seen.elapsed() < FRESH
                })
                .ok_or(Error::NOT_FOUND)?;
            if let Action::Receive(p, _) = &action {
                // Reject late polls before a stale child can change the registered
                // recipient or spend a new turn.
                if p.poll == 0
                    || p.steer_turn.as_deref().is_some_and(|token| {
                        p.idle
                            || p.binding.provider != vapor_proto::ProviderKind::Codex
                            || !request_id(token)
                    })
                    || live.input.as_ref().is_some_and(|old| p.poll <= old.poll)
                    || p.instance != live.instance
                    || p.binding.pid != pid
                    || p.binding.child_pid == 0
                    || p.binding.payer != lease.account_id.0
                    || p.binding.provider != lease.provider
                {
                    return Err(Error::CONFLICT);
                }
                let receiver = SelectionPresence {
                    session_id: subject.task_id.clone(),
                    binding: p.binding.clone(),
                };
                let child_birth =
                    vapor_os::peer::process_birth(p.binding.child_pid).ok_or(Error::NOT_FOUND)?;
                let generation = state
                    .tokens()
                    .register_selection_recipient(&wrapper, bearer, &receiver)
                    .ok_or(Error::FORBIDDEN)?;
                if live.input.as_ref().is_none_or(|old| {
                    old.lease != lease.token
                        || old.wrapper_generation != generation
                        || old.child_birth != child_birth
                        || old.receiver != receiver
                }) {
                    let mut nonce =
                        crate::local_auth::generate().map_err(|_| Error::SERVICE_UNAVAILABLE)?;
                    nonce.truncate(32);
                    let target = Target {
                        subject: subject.clone(),
                        instance: live.instance.clone(),
                        generation: nonce,
                    };
                    db.register_input_target(&target, now).map_err(storage)?;
                    live.input = Some(Offer {
                        phone: None,
                        steer_turn: None,
                        steering: None,
                        link_epochs: Vec::new(),
                        candidate: None,
                        choices: None,
                        target,
                        lease: lease.token,
                        wrapper_generation: generation,
                        receiver,
                        child_birth,
                        idle: false,
                        last: Instant::now(),
                        waiting: false,
                        reply: None,
                        claimed_prompt: None,
                        poll: 0,
                        prompt_revision: p.prompt_revision,
                    });
                }
            }
            let input = live.input.as_mut().ok_or(Error::NOT_FOUND)?;
            if !input.current(state, lease.token) {
                return Err(Error::CONFLICT);
            }
            let receive = matches!(action, Action::Receive(..));
            let enqueue = matches!(action, Action::Send(_, _))
                || matches!(&action,Action::Phone(cmd) if cmd.sending());
            let response = input.exchange(state, db, task, action, now)?;
            if receive {
                live.prompt.send_replace(input.idle && !input.waiting);
            }
            if enqueue && (input.waiting || input.steering.is_some()) {
                live.wake.send_replace(());
            }
            Ok(response)
        })
        .ok_or(Error::NOT_FOUND)?
}

impl Offer {
    fn current(&self, state: &DaemonState, lease: LeaseToken) -> bool {
        self.lease == lease
            && state.tokens().selection_recipient_current(
                &self.target.subject.session_id,
                &self.wrapper_generation,
                &self.receiver,
            )
            && vapor_os::peer::process_birth(self.receiver.binding.child_pid).as_ref()
                == Some(&self.child_birth)
    }

    fn fresh(&self) -> bool {
        self.last.elapsed() < Duration::from_secs(10)
    }

    fn available_for_summary(&self, state: &DaemonState, lease: LeaseToken) -> bool {
        self.idle
            && !self.waiting
            && self.steering.is_none()
            && self.fresh()
            && self.current(state, lease)
    }

    fn exchange(
        &mut self,
        state: &DaemonState,
        db: &VaporStore,
        task: &TaskRecord,
        action: Action,
        now: u64,
    ) -> Result<Response, Error> {
        if self.phone.as_ref().is_some_and(|grant| !grant.live(now)) {
            self.withdraw(db, now)?;
        }
        let available =
            task.attention.is_none() && matches!(task.state, TaskState::Working | TaskState::Idle);
        let fresh = self.fresh();
        let prompt = available && task.state == TaskState::Idle;
        let working = available && task.state == TaskState::Working;
        if !working || !fresh {
            self.steer_turn = None;
        }
        if !prompt
            || !fresh
            || matches!(&action, Action::Receive(p,_) if !p.idle || self.prompt_revision != p.prompt_revision)
        {
            self.idle = false;
        }
        if !self.idle
            && let Some(id) = &self.reply
        {
            db.refuse_interrupted_reply(&self.target, id, now)
                .map_err(storage)?;
            self.reply = None;
        }
        match action {
            Action::Phone(cmd) => self.phone_command(state, db, task, *cmd, now),
            Action::Read(subject) => {
                if !available || !fresh || subject != self.target.subject {
                    return Err(Error::NOT_FOUND);
                }
                Ok(answer(Availability {
                    target: self.target.clone(),
                    prompt_revision: self.prompt_revision,
                    idle: self.idle && !self.waiting,
                    steer_turn: self.steer_turn.clone(),
                }))
            }
            // spec[impl session.live.steer]
            Action::Send(send, remote) if send.timing == Timing::Steer => {
                if send.target.subject != self.target.subject {
                    return Err(Error::CONFLICT);
                }
                let current = self.steering.is_none()
                    && send.target == self.target
                    && self.steer_turn.is_some()
                    && self.steer_turn == send.steer_turn
                    && self.prompt_revision == send.prompt_revision;
                let epoch = db
                    .reading_enabled(&self.target.subject.host_id)
                    .ok()
                    .flatten();
                let (receipt, fresh) = state
                    .with_forum_quote_check(|check| {
                        let allowed = current && check(&send.text)?;
                        Ok(if let Some(grant) = &remote {
                            db.reserve_paired_input(&send, grant, now, allowed)
                                .map(|(r, new)| (r, new.is_some()))
                        } else {
                            db.reserve_steer(&send, allowed, now)
                        })
                    })
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                    .map_err(storage)?;
                if fresh {
                    self.steering = Some(Steering {
                        remote: remote.is_some(),
                        send,
                        epoch,
                        started: Instant::now(),
                    });
                    self.steer_turn = None;
                }
                Ok(answer(receipt))
            }
            Action::Send(send, remote) => {
                if !available
                    || !fresh
                    || send.target != self.target
                    || (send.timing == Timing::Reply
                        && (!self.idle || send.prompt_revision != self.prompt_revision))
                {
                    return Err(Error::CONFLICT);
                }
                let epoch = db
                    .reading_enabled(&self.target.subject.host_id)
                    .ok()
                    .flatten();
                let (receipt, previous) = state
                    .with_forum_quote_check(|check| {
                        if !check(&send.text)? {
                            return Ok(Err(Refusal::Unavailable));
                        }
                        Ok(if let Some(grant) = &remote {
                            db.reserve_paired_input(&send, grant, now, false)
                        } else {
                            db.queue_input_with_predecessors(&send, now)
                        })
                    })
                    .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                    .map_err(storage)?;
                if receipt.phase == Phase::Queued {
                    if let Some(previous) = previous {
                        if let Some(phone) = self.phone.as_mut() {
                            phone.keep(&previous);
                            if remote.is_some() {
                                phone.remember(&send);
                            }
                        }
                        self.link_epochs.retain(|(id, _)| previous.contains(id));
                        if let Some(epoch) = epoch {
                            self.link_epochs.push((send.request_id.clone(), epoch));
                        }
                    }
                    self.waiting = true;
                    if send.timing == Timing::Reply {
                        self.reply = Some(send.request_id);
                    }
                }
                Ok(answer(receipt))
            }
            Action::Receive(p, proof) => {
                // The serial wrapper finishes any previous turn in hand before it
                // polls again. A lost settlement leaves that receipt uncertain.
                self.last = Instant::now();
                self.poll = p.poll;
                self.prompt_revision = p.prompt_revision;
                // spec[impl session.live.queue]
                self.idle = p.idle
                    && prompt
                    && self
                        .claimed_prompt
                        .as_ref()
                        .is_none_or(|(revision, _)| p.prompt_revision > *revision);
                self.steer_turn = p.steer_turn.filter(|_| working);
                let Some(phone_ready) = self.checked_delivery(state, db, proof.as_deref(), now)
                else {
                    // A newly queued phone request must first have its own
                    // delivery check. Never use an earlier issuer response.
                    if self.steering.is_some() {
                        self.steer_turn = None;
                    }
                    return Ok(answer(None::<ClaimedInput>));
                };
                let (claim, epoch) = if let Some(Steering {
                    remote,
                    send,
                    epoch,
                    started,
                }) = self.steering.take()
                {
                    let permitted = (!remote || phone_ready)
                        && fresh
                        && started.elapsed() < Duration::from_secs(8)
                        && self.steer_turn.is_some()
                        && self.steer_turn == send.steer_turn
                        && self.prompt_revision == send.prompt_revision
                        && state
                            .with_forum_quote_check(|check| check(&send.text))
                            .unwrap_or(false);
                    if !permitted {
                        db.settle_input(
                            &self.target,
                            &SettleInput {
                                request_id: send.request_id,
                                observation:
                                    vapor_proto::selection_effects::WrapperObservation::Untyped,
                            },
                        )
                        .map_err(storage)?;
                        return Ok(answer(None::<ClaimedInput>));
                    }
                    let correction = ClaimedInput {
                        instance: self.target.instance.clone(),
                        binding: p.binding,
                        request_id: send.request_id,
                        text: send.text,
                        steer_turn: self.steer_turn.take(),
                    };
                    (Some(correction), epoch)
                } else {
                    if !self.idle || !self.waiting {
                        return Ok(answer(None::<ClaimedInput>));
                    }
                    let claim = state
                        .with_forum_quote_check(|check| {
                            Ok(db.claim_input_with_paired(
                                &self.target,
                                &p.binding,
                                now,
                                check,
                                &|id| {
                                    if !phone_ready {
                                        return None;
                                    }
                                    self.phone.as_ref()?.queued(id)
                                },
                            ))
                        })
                        .map_err(|_| Error::SERVICE_UNAVAILABLE)?
                        .map_err(storage)?;
                    if let Some(phone) = self.phone.as_mut() {
                        phone.claimed(claim.as_ref());
                    }
                    self.reply = None;
                    if let Some(turn) = &claim {
                        self.claimed_prompt = Some((p.prompt_revision, turn.request_id.clone()));
                    }
                    self.waiting = claim.is_some();
                    self.idle = claim.is_none();
                    let epoch = claim.as_ref().and_then(|turn| {
                        self.link_epochs
                            .iter()
                            .position(|(id, _)| *id == turn.request_id)
                            .map(|i| self.link_epochs.swap_remove(i).1)
                    });
                    (claim, epoch)
                };
                // A read grant can be removed while the queue transaction is
                // waiting for the store. Check the fresh snapshot after commit
                // and before returning any text to the wrapper.
                if let Some(turn) = &claim
                    && !self.private_claim_valid(state, db, proof.as_deref(), turn)
                {
                    db.settle_input(
                        &self.target,
                        &SettleInput {
                            request_id: turn.request_id.clone(),
                            observation:
                                vapor_proto::selection_effects::WrapperObservation::Untyped,
                        },
                    )
                    .map_err(storage)?;
                    if self
                        .claimed_prompt
                        .as_ref()
                        .is_some_and(|(_, id)| id == &turn.request_id)
                    {
                        self.claimed_prompt = None;
                    }
                    return Ok(answer(None::<ClaimedInput>));
                }
                if let Some(turn) = &claim {
                    use vapor_library::capture::{self, Source};
                    self.candidate = epoch
                        .filter(|epoch| {
                            db.reading_enabled(&self.target.subject.host_id)
                                .ok()
                                .flatten()
                                == Some(*epoch)
                        })
                        .and_then(|epoch| {
                            let selection = capture::select(&turn.text, Source::SentByPerson, true);
                            (!selection.items.is_empty()).then(|| Candidate {
                                request: turn.request_id.clone(),
                                epoch,
                                selection,
                            })
                        });
                }
                Ok(answer(claim))
            }
            Action::Settle(done) => {
                use vapor_library::capture::Decision;
                let receipt = db.settle_input(&self.target, &done).map_err(storage)?;
                if receipt.phase == Phase::Refused
                    && self
                        .claimed_prompt
                        .as_ref()
                        .is_some_and(|(_, id)| *id == receipt.request_id)
                {
                    self.claimed_prompt = None;
                }
                if self
                    .candidate
                    .as_ref()
                    .is_some_and(|v| v.request == receipt.request_id)
                    && let Some(pending) = self.candidate.take()
                    && receipt.phase == Phase::Submitted
                {
                    let subject = &self.target.subject;
                    let scope = vapor_store::reading::Scope {
                        host: subject.host_id.clone(),
                        kind: "session".into(),
                        id: subject.task_id.clone(),
                    };
                    // Capturing a URL is secondary. Never replay an accepted
                    // prompt when the library is full or its policy changed.
                    match pending.selection.decision {
                        Decision::Save => {
                            let _ =
                                db.reading_capture(&scope, &pending.selection, pending.epoch, now);
                        }
                        Decision::Choose => {
                            self.choices = Some((
                                pending.epoch,
                                pending
                                    .selection
                                    .items
                                    .iter()
                                    .map(|v| v.canonical_url().as_str().to_owned())
                                    .collect(),
                            ));
                        }
                        Decision::Ignore => {}
                    }
                }
                Ok(answer(receipt))
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn expire_test_prompt(state: &DaemonState, lease: &vapor_proto::Lease) {
    let mut sessions = state.approval_controls().0.lock().unwrap();
    let live = sessions.get_mut(&lease.session_id.0).unwrap();
    assert!(*live.prompt.borrow());
    live.input.as_mut().unwrap().last = Instant::now() - Duration::from_secs(11);
}

#[cfg(test)]
pub(crate) async fn test_prompt(
    state: &DaemonState,
    lease: &vapor_proto::Lease,
    poll: u64,
    idle: bool,
) {
    let lease = lease.clone();
    let state = state.clone();
    crate::blocking::run(move || {
        let session = lease.session_id.0;
        let pid = std::process::id();
        let (wrapper, _) = state.tokens().issue(&session, "fixture").unwrap().unwrap();
        let id = state.task_id_for_session(&session).unwrap();
        let claim = ReceiveInput {
            session_id: session.clone(),
            instance: "c".repeat(32),
            poll,
            prompt_revision: 1,
            idle,
            steer_turn: None,
            binding: vapor_proto::selection_effects::SelectionBinding {
                pid,
                child_pid: pid,
                provider: lease.provider,
                payer: lease.account_id.0,
            },
        };
        let response = dispatch(
            &state,
            &state.vapor_store().unwrap(),
            &id,
            session,
            Action::Receive(claim, None),
            Some(pid),
            &wrapper,
        )
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    })
    .await
    .unwrap();
}

#[cfg(test)]
mod tests {
    use crate::{http, state::DaemonState};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    // spec[verify session.commands.durable+2]
    #[tokio::test]
    async fn session_input_bound_to_the_selected_wrapper_until_one_submission() {
        use super::*;
        use axum::body::to_bytes;
        use serde_json::{Value, json};
        use vapor_proto::{
            AccountRecord, AdoptSessionRequest, Lease, ModelTier, ProviderKind, SessionId,
            session_approval::PermissionMode,
        };
        let pid = std::process::id();
        let Some(_) = vapor_os::peer::process_birth(pid) else {
            return;
        };
        let state = DaemonState::new(Default::default(), None, None);
        let person = "fixture-person";
        state.set_local_token(person.into());
        let now = DaemonState::now_secs();
        let account: AccountRecord = serde_json::from_value(json!({
            "id":"codex:test", "provider":"codex", "label":"Fixture", "readiness":"ready",
            "active_sessions":0,"active_frontier_sessions":0,"supports_images":true,
            "usage":{"observed_at_secs":now,"groups":[],"earned_reset_available":false}
        }))
        .unwrap();
        state.ledger().write().await.upsert_account(account.clone());
        let mut destinations = Vec::new();
        for (n, name) in [(1, "first"), (2, "second")] {
            let session_id = SessionId(name.into());
            state.ledger().write().await.restore_leases(
                vec![Lease {
                    token: LeaseToken(n),
                    session_id: session_id.clone(),
                    host_id: state.host_id().clone(),
                    account_id: account.id.clone(),
                    provider: ProviderKind::Codex,
                    tier: ModelTier::Standard,
                    acquired_at_secs: now,
                    expires_at_secs: now + 120,
                }],
                now,
            );
            let task = state
                .adopt_session(AdoptSessionRequest {
                    pid,
                    host_id: Some(state.host_id().clone()),
                    session_id,
                    account_id: account.id.clone(),
                    provider: ProviderKind::Codex,
                    cwd: "/same/project".into(),
                    rex_session: None,
                    rex_block: None,
                    native_session_id: None,
                })
                .await
                .unwrap();
            let instance = format!("{n:032x}");
            let (token, _) = state.tokens().issue(name, "fixture").unwrap().unwrap();
            let sync = Synchronize {
                session_id: name.into(),
                instance: instance.clone(),
                sequence: 1,
                applied_revision: None,
                limits: Limits {
                    permissions: PermissionMode::Review,
                    launch_questions: false,
                    transient_retries: false,
                },
            };
            synchronize(&state, Some(Peer::Process(pid)), &sync, true).unwrap();
            let p = json!({"session_id":name,"instance":instance,"idle":false,"poll":1,"prompt_revision":1,
                "binding":{"pid":pid,"child_pid":pid,"provider":"codex","payer":"codex:test"}});
            destinations.push((token, p, task));
        }
        let router = http::router(state.clone());
        let call = |op: &str, actor: &str, data: &Value| {
            let app = router.clone();
            let pointer = if actor == person { 1 } else { pid };
            let path = if op.starts_with("/v1/links/") {
                op.to_owned()
            } else {
                format!("/v2/session-input/{op}")
            };
            let request = Request::post(path)
                .extension(ConnectInfo(Peer::Process(pointer)))
                .header("host", "127.0.0.1:7845")
                .header("authorization", format!("Bearer {actor}"))
                .header("content-type", "application/json")
                .body(Body::from(data.to_string()))
                .unwrap();
            async move {
                let response = app.oneshot(request).await.unwrap();
                let code = response.status();
                let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
                (
                    code,
                    serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
                )
            }
        };
        for (who, p, _) in &destinations {
            assert_eq!(call("receive", who, p).await, (StatusCode::OK, Value::Null));
        }
        let (first, a, mut task_a) = destinations.remove(0);
        let (second, mut b, mut task_b) = destinations.remove(0);
        let mut sequence = 1;
        let mut frame = |idle: bool, revision: u64| {
            sequence += 1;
            b["poll"] = json!(sequence);
            b["idle"] = json!(idle);
            b["prompt_revision"] = json!(revision);
            b.clone()
        };
        assert_eq!(task_a.title, task_b.title);
        let subject = json!(binding(&state, &task_b).unwrap().0);
        let (code, offered) = call("read", person, &subject).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(offered["idle"], false);
        let id = "a".repeat(32);
        assert_eq!(offered["prompt_revision"], 1);
        // spec[verify session.live.steer]
        let turn = "7".repeat(32);
        let advertised = |mut frame: Value| {
            frame["steer_turn"] = json!(turn);
            frame
        };
        task_b.state = TaskState::Working;
        state.hold_tasks().upsert(task_b.clone());
        let mut steer = json!({"request_id":"81".repeat(16), "target":offered["target"],
            "prompt_revision":1, "timing":"steer", "text":"Use the second mirror","steer_turn":turn});
        assert!(offered.get("steer_turn").is_none());
        assert_eq!(call("send", person, &steer).await.1["phase"], "refused");
        assert_eq!(
            call("receive", &second, &advertised(frame(false, 1)))
                .await
                .1,
            Value::Null
        );
        assert_eq!(call("read", person, &subject).await.1["steer_turn"], turn);
        assert_eq!(call("send", &second, &steer).await.0, StatusCode::FORBIDDEN);
        // Support appeared after the refusal. Replaying its ID grants nothing.
        assert_eq!(call("send", person, &steer).await.1["phase"], "refused");
        steer["request_id"] = json!("82".repeat(16));
        assert_eq!(
            call("send", person, &steer).await.1["phase"],
            "outcome_unknown"
        );
        // A menu appeared before delivery. Refuse without putting it at the
        // head of the next idle prompt.
        assert_eq!(
            call("receive", &second, &frame(false, 2)).await.1,
            Value::Null
        );
        let key = json!({"subject":subject,"request_id":steer["request_id"]});
        assert_eq!(call("status", person, &key).await.1["phase"], "refused");
        assert_eq!(
            call("receive", &second, &advertised(frame(false, 3)))
                .await
                .1,
            Value::Null
        );
        steer["request_id"] = json!("83".repeat(16));
        assert_eq!(call("send", person, &steer).await.1["phase"], "refused");
        steer["request_id"] = json!("84".repeat(16));
        steer["prompt_revision"] = json!(3);
        assert_eq!(
            call("send", person, &steer).await.1["phase"],
            "outcome_unknown"
        );
        let correction = call("receive", &second, &advertised(frame(false, 3)))
            .await
            .1;
        assert_eq!(correction["steer_turn"], turn);
        assert_eq!(correction["text"], "Use the second mirror");
        assert_eq!(correction["request_id"], steer["request_id"]);
        let done = json!({"request_id":steer["request_id"],"observation":"submitted"});
        assert_eq!(call("settle", &second, &done).await.1["phase"], "submitted");
        assert_eq!(call("send", person, &steer).await.1["phase"], "submitted");
        assert_eq!(
            call("receive", &second, &advertised(frame(false, 3)))
                .await
                .1,
            Value::Null
        );
        assert_eq!(
            call("receive", &second, &frame(false, 1)).await.1,
            Value::Null
        );
        // spec[verify library.capture.prompt-links+2]
        use vapor_store::reading::{Filter, Scope};
        let db = state.vapor_store().unwrap();
        let scope = Scope {
            host: subject["host_id"].as_str().unwrap().into(),
            kind: "session".into(),
            id: subject["task_id"].as_str().unwrap().into(),
        };
        let policy = |revision: u64| json!({"host_id":scope.host,"revision":revision});
        let on = "/v1/links/on";
        let off = "/v1/links/off";
        assert_eq!(call(on, &second, &policy(0)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            call("/v1/links/status", person, &json!({"host_id":scope.host}))
                .await
                .1,
            json!({"host_id":scope.host,"enabled":false,"revision":0})
        );
        assert_eq!(
            call(on, person, &policy(0)).await.1,
            json!({"host_id":scope.host,"enabled":true,"revision":1})
        );
        let links = || db.reading_list(&scope, &Filter::default()).unwrap().len();
        let mut send = json!({"request_id":id,"target":offered["target"],
            "prompt_revision":offered["prompt_revision"],"text":"Keep  both examples https://example.org/a https://example.org/b","timing":"reply"});
        assert_eq!(call("send", person, &send).await.0, StatusCode::CONFLICT);
        send["timing"] = json!("queue");
        for _ in 0..2 {
            assert_eq!(call("send", person, &send).await.1["phase"], "queued");
        }
        let busy = frame(false, 1);
        assert_eq!(
            call("receive", &second, &busy).await,
            (StatusCode::OK, Value::Null)
        );
        assert_eq!(
            call("receive", &first, &busy).await.0,
            StatusCode::FORBIDDEN
        );
        task_a.state = TaskState::Idle;
        task_b.state = TaskState::Idle;
        state.hold_tasks().upsert(task_a);
        state.hold_tasks().upsert(task_b.clone());
        let mut other = a;
        other["idle"] = json!(true);
        other["poll"] = json!(2);
        other["prompt_revision"] = json!(2);
        assert_eq!(
            call("receive", &first, &other).await,
            (StatusCode::OK, Value::Null)
        );
        let ready = frame(true, 2);
        let (code, claimed) = call("receive", &second, &ready).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            claimed["text"],
            "Keep  both examples https://example.org/a https://example.org/b"
        );
        assert_eq!(claimed["request_id"], id);
        for replay in [&ready, &busy] {
            assert_eq!(
                call("receive", &second, replay).await.0,
                StatusCode::CONFLICT
            );
        }
        let key = json!({"subject":subject,"request_id":id});
        assert_eq!(
            call("status", person, &key).await.1["phase"],
            "outcome_unknown"
        );
        assert_eq!(links(), 0);
        let done = json!({"request_id":id,"observation":"submitted"});
        assert_eq!(call("settle", &first, &done).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call("settle", &second, &done).await.1["phase"], "submitted");
        assert_eq!(call("status", person, &key).await.1["phase"], "submitted");
        let tab = json!({"subject":{"host_id":scope.host,"kind":"session","id":scope.id}});
        let (code, list) = call("/v1/links/list", person, &tab).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(list["hits"].as_array().unwrap().len(), 2);
        assert_eq!(call("cancel", person, &key).await.1["phase"], "submitted");
        assert_eq!(links(), 2);
        assert_eq!(call("settle", &second, &done).await.1["phase"], "submitted");
        assert_eq!(links(), 2);
        assert_eq!(
            call(off, person, &policy(1)).await.1,
            json!({"host_id":scope.host,"enabled":false,"revision":2})
        );
        assert_eq!(call(on, person, &policy(0)).await.0, StatusCode::CONFLICT);
        let article = "https://example.org/seaside";
        assert!(vapor_library::capture::eligible(article).is_some());
        send["text"] = json!(article);
        let mut revision = 4;
        assert_eq!(
            call("receive", &second, &frame(true, revision)).await,
            (StatusCode::OK, Value::Null)
        );
        assert_eq!(call("read", person, &subject).await.1["idle"], true);
        // A new idle frame cannot authorize an old immediate reply. A queued turn
        // may follow the same conversation across a change of prompt.
        for (immediate, queued, interruption) in [
            ("b", "c", "busy"),
            ("d", "e", "stale"),
            ("f", "1", "between polls"),
            ("4", "5", "attention"),
        ] {
            send["timing"] = json!("reply");
            send["request_id"] = json!(immediate.repeat(32));
            send["prompt_revision"] = json!(revision - 1);
            assert_eq!(call("send", person, &send).await.0, StatusCode::CONFLICT);
            send["prompt_revision"] = json!(revision);
            assert_eq!(call("send", person, &send).await.1["phase"], "queued");
            let reply = json!({"subject":subject,"request_id":send["request_id"]});
            send["timing"] = json!("queue");
            send["prompt_revision"] = json!(1);
            send["request_id"] = json!(queued.repeat(32));
            assert_eq!(call("send", person, &send).await.1["phase"], "queued");
            // Newly enabling saving must not reach back into the queue.
            // A duplicate request ID only reads the previous receipt.
            if interruption == "busy" {
                assert_eq!(call(on, person, &policy(2)).await.0, StatusCode::OK);
                assert_eq!(call("send", person, &send).await.1["phase"], "queued");
            } else if interruption == "stale" {
                assert_eq!(call(off, person, &policy(3)).await.0, StatusCode::OK);
                assert_eq!(call(on, person, &policy(4)).await.0, StatusCode::OK);
            }
            match interruption {
                "busy" => assert_eq!(
                    call("receive", &second, &frame(false, revision)).await,
                    (StatusCode::OK, Value::Null)
                ),
                "stale" => {
                    state
                        .approval_controls()
                        .0
                        .lock()
                        .unwrap()
                        .get_mut("second")
                        .unwrap()
                        .input
                        .as_mut()
                        .unwrap()
                        .last -= std::time::Duration::from_secs(11)
                }
                "attention" => {
                    task_b.state = TaskState::Waiting;
                    state.hold_tasks().upsert(task_b.clone());
                    assert_eq!(
                        call("read", person, &subject).await.0,
                        StatusCode::NOT_FOUND
                    );
                    task_b.state = TaskState::Idle;
                    state.hold_tasks().upsert(task_b.clone());
                }
                _ => revision += 2,
            }
            let (code, claim) = call("receive", &second, &frame(true, revision)).await;
            assert_eq!(code, StatusCode::OK);
            assert_eq!(claim["request_id"], send["request_id"], "{interruption}");
            assert_eq!(call("status", person, &reply).await.1["phase"], "refused");
            if interruption == "between polls" {
                assert_eq!(call(off, person, &policy(5)).await.0, StatusCode::OK);
            }
            let settled = json!({"request_id":send["request_id"],"observation":"submitted"});
            assert_eq!(
                call("settle", &second, &settled).await.1["phase"],
                "submitted"
            );
            assert_eq!(
                links(),
                2,
                "{interruption} must respect consent at both send and settlement"
            );
            revision += 2;
            assert_eq!(
                call("receive", &second, &frame(true, revision)).await,
                (StatusCode::OK, Value::Null)
            );
        }
        // spec[verify session.live.queue]
        // The same idle prompt may appear in several polls, even after
        // successful submission. A second message waits for a new turn.
        let queued = |request: &str, text: &str| {
            json!({"target":offered["target"],
            "prompt_revision":revision, "timing":"queue", "request_id":request.repeat(16), "text":text})
        };
        let one = queued("61", "Check the first source.");
        let two = queued("62", "Then check the second.");
        for message in [&one, &two] {
            assert_eq!(call("send", person, message).await.1["phase"], "queued");
            assert_eq!(call("read", person, &subject).await.1["idle"], false);
        }
        for message in [&one, &two] {
            let claim = call("receive", &second, &frame(true, revision)).await.1;
            assert_eq!(claim["request_id"], message["request_id"]);
            assert_eq!(claim["text"], message["text"]);
            assert_eq!(
                call("receive", &second, &frame(true, revision)).await,
                (StatusCode::OK, Value::Null)
            );
            let done = json!({"request_id":message["request_id"],"observation":"submitted"});
            assert_eq!(call("settle", &second, &done).await.1["phase"], "submitted");
            assert_eq!(
                call("receive", &second, &frame(true, revision)).await,
                (StatusCode::OK, Value::Null)
            );
            assert_eq!(
                call("receive", &second, &frame(false, revision + 1)).await,
                (StatusCode::OK, Value::Null)
            );
            revision += 2;
        }
        assert_eq!(
            call("receive", &second, &frame(true, revision)).await,
            (StatusCode::OK, Value::Null)
        );
        // Lose a settlement. The wrapper finishes before its next poll. No
        // duplicate poll or late settlement may grant or erase another claim.
        let lost_id = "2".repeat(32);
        send["request_id"] = json!(lost_id);
        send["timing"] = json!("reply");
        send["prompt_revision"] = json!(revision);
        assert_eq!(call("send", person, &send).await.1["phase"], "queued");
        let poll = frame(true, revision);
        assert_eq!(
            call("receive", &second, &poll).await.1["request_id"],
            lost_id
        );
        send["request_id"] = json!("3".repeat(32));
        send["timing"] = json!("queue");
        assert_eq!(call("send", person, &send).await.1["phase"], "queued");
        assert_eq!(
            call("receive", &second, &poll).await.0,
            StatusCode::CONFLICT
        );
        let next = frame(true, revision + 2);
        assert_eq!(
            call("receive", &second, &next).await.1["request_id"],
            send["request_id"]
        );
        let lost = json!({"subject": subject, "request_id":lost_id});
        assert_eq!(
            call("status", person, &lost).await.1["phase"],
            "outcome_unknown"
        );
        let late = json!({"request_id":lost_id,"observation":"submitted"});
        assert_eq!(call("settle", &second, &late).await.1["phase"], "submitted");
        assert_eq!(call("read", person, &subject).await.1["idle"], false);
        // A restart loses the in-memory offer. Registering again, even while
        // busy, must retire undeliverable turns without waiting for a new send.
        let claimed = json!({"subject": subject, "request_id":send["request_id"]});
        send["request_id"] = json!("6".repeat(32));
        assert_eq!(call("send", person, &send).await.1["phase"], "queued");
        let queued = json!({"subject": subject, "request_id":send["request_id"]});
        state
            .approval_controls()
            .0
            .lock()
            .unwrap()
            .get_mut("second")
            .unwrap()
            .input = None;
        assert_eq!(
            call("receive", &second, &frame(false, revision + 3)).await,
            (StatusCode::OK, Value::Null)
        );
        assert_eq!(call("status", person, &queued).await.1["phase"], "refused");
        assert_eq!(
            call("status", person, &claimed).await.1["phase"],
            "outcome_unknown"
        );
        assert_eq!(call("status", person, &lost).await.1["phase"], "submitted");
        assert_eq!(
            call("receive", &second, &frame(true, revision + 4)).await,
            (StatusCode::OK, Value::Null)
        );
        state.ledger().write().await.release(LeaseToken(2));
        assert_eq!(
            call("receive", &second, &frame(true, revision + 2)).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(call("read", person, &subject).await.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn session_input_routes_separate_the_person_from_both_agent_and_wrapper() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("fixture-person".into());
        let (wrapper, agent) = state.tokens().issue("one", "first").unwrap().unwrap();
        let local = http::router(state.clone());
        let relay = http::relay_router(state);
        let req = |path: &str, who: &str| {
            Request::post(format!("/v2/session-input/{path}"))
                .header("host", "127.0.0.1:7845")
                .header("authorization", format!("Bearer {who}"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap()
        };
        for path in ["read", "send", "status", "cancel", "receive", "settle"] {
            let wrong = if matches!(path, "receive" | "settle") {
                "fixture-person"
            } else {
                &wrapper
            };
            for who in [agent.as_str(), wrong] {
                assert_eq!(
                    local
                        .clone()
                        .oneshot(req(path, who))
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::FORBIDDEN,
                    "{path}"
                );
            }
            assert!(
                !relay
                    .clone()
                    .oneshot(req(path, "fixture-person"))
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
    }
}
