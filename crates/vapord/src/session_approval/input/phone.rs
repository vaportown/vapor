// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A single short-lived grant lives in exactly one enrolled Offer. Neither
//! replacing the wrapper nor restarting the host can restore queued phone text.

use super::*;
use crate::relay::paired::input::recipient;
use serde::Deserialize;
use serde_json::json;
use vapor_proto::{
    session_input::paired::{Form, LIFETIME, Locator, Submission, actions_valid},
    session_views::{
        opaque_id,
        paired::{PairedSessionAudience, device_identifier},
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Select {
    subject: Subject,
    device_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    subject: Subject,
    device_id: String,
    view_id: String,
    row_id: String,
    actions: Vec<Timing>,
}

pub(super) struct Grant {
    who: Verified,
    locator: Locator,
    actions: Vec<Timing>,
    expires_at: u64,
    started: Instant,
    approved: bool,
    // Pending text disappears on revocation. A request locator survives
    // cancellation or delivery, only within this bounded phone grant.
    receipts: Vec<String>,
    drafts: HashMap<String, String>,
}

impl Grant {
    pub(super) fn live(&self, now: u64) -> bool {
        now < self.expires_at && self.started.elapsed() < Duration::from_secs(LIFETIME)
    }
    pub(super) fn keep(&mut self, previous: &[String]) {
        self.drafts.retain(|id, _| previous.contains(id));
    }
    pub(super) fn remember(&mut self, send: &SendInput) {
        self.drafts
            .insert(send.request_id.clone(), send.text.clone());
    }
    pub(super) fn claimed(&mut self, claim: Option<&ClaimedInput>) {
        if let Some(input) = claim {
            self.drafts.remove(&input.request_id);
        } else {
            self.drafts.clear();
        }
    }
    pub(super) fn queued(&self, id: &str) -> Option<String> {
        self.drafts.get(id).cloned()
    }
}

pub(crate) enum Operation {
    Prepare(Subject, Vec<Timing>),
    Approve,
    Read,
    Send(Submission),
    Receipt(String, bool),
}

pub(super) struct Command {
    locator: Locator,
    operation: Operation,
    proof: Verified,
}

impl Command {
    pub(super) fn sending(&self) -> bool {
        matches!(self.operation, Operation::Send(_))
    }
}

fn items(
    state: &DaemonState,
    db: &VaporStore,
    subject: &Subject,
    phone: &str,
    expected: Option<(&str, &str)>,
) -> Option<(String, String, PairedSessionAudience)> {
    state
        .with_forum_quote_check(|check| db.paired_input_row(subject, phone, expected, check))
        .ok()
        .flatten()
}

#[inline]
fn member(
    state: &DaemonState,
    db: &VaporStore,
    subject: &Subject,
    loc: &Locator,
    proof: &Verified,
) -> bool {
    // The same command enum serves local and paired callers. Keep the
    // approval and delivery paths unreachable even inside a default host.
    if !cfg!(feature = "paired-session-input") {
        return false;
    }
    let who = &proof.who;
    loc.matches(who)
        && proof.current(state)
        && items(
            state,
            db,
            subject,
            &loc.device_id,
            Some((&loc.view_id, &loc.row_id)),
        )
        .is_some_and(|(_, _, reader)| {
            reader.account_id == who.account_id && reader.host_device_id == who.host_device_id
        })
}

fn supported(offer: &Offer) -> Vec<Timing> {
    let mut actions = vec![Timing::Reply, Timing::Queue];
    if offer.receiver.binding.provider == vapor_proto::ProviderKind::Codex {
        actions.push(Timing::Steer);
    }
    actions
}

fn select(state: &DaemonState, query: Select) -> Result<Response, Error> {
    let subject = query.subject;
    if !subject.valid() || subject.host_id != state.host_id().0 {
        return Err(Error::BAD_REQUEST);
    }
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let rows = db
        .shared_session_rows(&subject)
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let mut value = json!({"actions":[],"views":rows});
    let sessions = state
        .approval_controls()
        .0
        .lock()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let Some(offer) = sessions
        .get(&subject.session_id)
        .and_then(|s| s.input.as_ref())
        .filter(|o| o.target.subject == subject)
    else {
        return Ok(answer(value));
    };
    if let Some(phone) = query.device_id
        && let Some((view, row, _)) = items(state, &db, &subject, &phone, None)
    {
        value["view_id"] = json!(view);
        value["row_id"] = json!(row);
        value["actions"] = json!(supported(offer));
    }
    if let Some(g) = &offer.phone
        && g.live(DaemonState::now_secs())
    {
        value["current"] = json!({"locator":g.locator,"actions":g.actions,"expires_at":g.expires_at,"approved":g.approved});
    }
    Ok(answer(value))
}

fn revoke(state: &DaemonState, loc: Locator) -> Result<Response, Error> {
    if !loc.valid() || loc.host_id != state.host_id().0 {
        return Err(Error::BAD_REQUEST);
    }
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let mut sessions = state
        .approval_controls()
        .0
        .lock()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    for offer in sessions.values_mut().filter_map(|s| s.input.as_mut()) {
        if offer.phone.as_ref().is_some_and(|g| g.locator == loc) {
            offer.withdraw(&db, DaemonState::now_secs())?;
            return Ok(answer(json!({"applied":true})));
        }
    }
    Ok(answer(json!({"applied":false})))
}

pub(super) async fn manage(state: DaemonState, op: &str, body: Bytes) -> Result<Response, Error> {
    let (loc, action, proof) = match op {
        "selection" => {
            return crate::blocking::run(move || select(&state, decode(&body)?))
                .await
                .unwrap_or(Err(Error::SERVICE_UNAVAILABLE));
        }
        "revoke" => {
            return crate::blocking::run(move || revoke(&state, decode(&body)?))
                .await
                .unwrap_or(Err(Error::SERVICE_UNAVAILABLE));
        }
        "prepare" => {
            let d: Prepare = decode(&body)?;
            if !d.subject.valid()
                || d.subject.host_id != state.host_id().0
                || !device_identifier(&d.device_id)
                || !opaque_id(&d.view_id, "g-")
                || !opaque_id(&d.row_id, "r-")
                || !actions_valid(&d.actions)
            {
                return Err(Error::BAD_REQUEST);
            }
            let proof = recipient(&state, &d.device_id)
                .await
                .ok_or(Error::FORBIDDEN)?;
            let random = crate::local_auth::generate().map_err(|_| Error::SERVICE_UNAVAILABLE)?;
            let locator = Locator {
                version: 1,
                issuer: proof.who.issuer.clone(),
                audience: proof.who.audience.clone(),
                host_id: d.subject.host_id.clone(),
                device_id: d.device_id,
                grant_id: format!("i-{}", &random[..32]),
                view_id: d.view_id,
                row_id: d.row_id,
            };
            (locator, Operation::Prepare(d.subject, d.actions), proof)
        }
        "approve" => {
            let loc: Locator = decode(&body)?;
            if !loc.valid() || loc.host_id != state.host_id().0 {
                return Err(Error::BAD_REQUEST);
            }
            let proof = recipient(&state, &loc.device_id)
                .await
                .ok_or(Error::FORBIDDEN)?;
            (loc, Operation::Approve, proof)
        }
        _ => return Err(Error::NOT_FOUND),
    };
    crate::blocking::run(move || perform(&state, loc, action, proof))
        .await
        .unwrap_or(Err(Error::SERVICE_UNAVAILABLE))
}

// An empty check means a send raced the wrapper's poll. Delay it by one
// poll for its own check. A failed check instead refuses the pending text.
pub(super) struct Delivery {
    grant_id: String,
    attempts: usize,
    proof: Option<Verified>,
}

/// Obtain a fresh issuer snapshot outside all task, wrapper and database locks.
/// A busy session with no correction in flight needs no network traffic.
pub(super) async fn delivery_check(
    state: &DaemonState,
    session: &str,
    body: &Bytes,
) -> Option<Box<Delivery>> {
    let p: ReceiveInput = decode(body).ok()?;
    if p.session_id != session {
        return None;
    }
    let (locator, attempts) = {
        let sessions = state.approval_controls().0.lock().ok()?;
        let offer = sessions.get(session)?.input.as_ref()?;
        let grant = offer.phone.as_ref()?;
        if !grant.approved
            || !grant.live(DaemonState::now_secs())
            || !(p.idle && !grant.drafts.is_empty()
                || offer.steering.as_ref().is_some_and(|s| s.remote))
        {
            return None;
        }
        (grant.locator.clone(), grant.receipts.len())
    };
    let proof = recipient(state, &locator.device_id).await;
    Some(Box::new(Delivery {
        grant_id: locator.grant_id,
        attempts,
        proof,
    }))
}

pub(crate) fn perform(
    state: &DaemonState,
    locator: Locator,
    operation: Operation,
    proof: Verified,
) -> Result<Response, Error> {
    if !cfg!(feature = "paired-session-input")
        || !locator.matches(&proof.who)
        || !proof.current(state)
    {
        return Err(Error::FORBIDDEN);
    }
    let wrapper = if let Operation::Prepare(subject, _) = &operation {
        subject.session_id.clone()
    } else {
        let sessions = state
            .approval_controls()
            .0
            .lock()
            .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
        sessions
            .iter()
            .find_map(|(id, p)| {
                let g = p.input.as_ref()?.phone.as_ref()?;
                (g.locator == locator).then(|| id.clone())
            })
            .ok_or(Error::NOT_FOUND)?
    };
    let db = state
        .vapor_store()
        .map_err(|_| Error::SERVICE_UNAVAILABLE)?;
    let id = state
        .task_id_for_session(&wrapper)
        .ok_or(Error::NOT_FOUND)?;
    dispatch(
        state,
        &db,
        &id,
        wrapper,
        Action::Phone(Box::new(Command {
            locator,
            operation,
            proof,
        })),
        None,
        "",
    )
}

impl Offer {
    pub(super) fn withdraw(&mut self, db: &VaporStore, now: u64) -> Result<(), Error> {
        if let Some(grant) = self.phone.take() {
            // Remove live authority before cleanup. Placeholder rows cannot
            // deliver even if durable receipt cleanup fails.
            if self.steering.as_ref().is_some_and(|s| s.remote)
                && let Some(s) = self.steering.take()
            {
                db.settle_input(
                    &self.target,
                    &SettleInput {
                        request_id: s.send.request_id,
                        observation: vapor_proto::selection_effects::WrapperObservation::Untyped,
                    },
                )
                .map_err(storage)?;
            }
            for id in grant.drafts.keys() {
                db.refuse_interrupted_reply(&self.target, id, now)
                    .map_err(storage)?;
                if self.reply.as_ref() == Some(id) {
                    self.reply = None;
                }
            }
        }
        Ok(())
    }

    pub(super) fn checked_delivery(
        &self,
        state: &DaemonState,
        db: &VaporStore,
        delivery: Option<&Delivery>,
        now: u64,
    ) -> Option<bool> {
        let Some(g) = self.phone.as_ref() else {
            return Some(false);
        };
        let remote = match &self.steering {
            Some(s) => s.remote,
            None => self.idle && self.waiting && !g.drafts.is_empty(),
        };
        if !remote {
            return Some(false);
        }
        let d = delivery
            .filter(|d| d.grant_id == g.locator.grant_id && d.attempts == g.receipts.len())?;
        Some(
            d.proof
                .as_ref()
                .is_some_and(|verified| self.verified_phone(state, db, verified, now)),
        )
    }

    pub(super) fn private_claim_valid(
        &self,
        state: &DaemonState,
        db: &VaporStore,
        delivery: Option<&Delivery>,
        turn: &ClaimedInput,
    ) -> bool {
        let Some(g) = self
            .phone
            .as_ref()
            .filter(|g| g.receipts.contains(&turn.request_id))
        else {
            return true;
        };
        delivery
            .filter(|d| d.grant_id == g.locator.grant_id && d.attempts == g.receipts.len())
            .and_then(|d| d.proof.as_ref())
            .is_some_and(|verified| {
                self.verified_phone(state, db, verified, DaemonState::now_secs())
            })
    }

    fn verified_phone(
        &self,
        state: &DaemonState,
        db: &VaporStore,
        proof: &Verified,
        now: u64,
    ) -> bool {
        self.phone.as_ref().is_some_and(|g| {
            g.approved
                && g.live(now)
                && g.who.same(proof)
                && member(state, db, &self.target.subject, &g.locator, proof)
        })
    }

    pub(super) fn phone_command(
        &mut self,
        state: &DaemonState,
        db: &VaporStore,
        task: &TaskRecord,
        cmd: Command,
        now: u64,
    ) -> Result<Response, Error> {
        let Command {
            locator,
            operation,
            proof,
        } = cmd;
        if !member(state, db, &self.target.subject, &locator, &proof) {
            return Err(Error::FORBIDDEN);
        }
        if let Operation::Prepare(subject, actions) = operation {
            if self.phone.is_some()
                || subject != self.target.subject
                || !actions_valid(&actions)
                || actions.iter().any(|a| !supported(self).contains(a))
            {
                return Err(Error::CONFLICT);
            }
            let expires_at = now + LIFETIME;
            let result =
                answer(json!({"locator":locator,"actions":actions,"expires_at":expires_at}));
            self.phone = Some(Box::new(Grant {
                who: proof,
                locator,
                actions,
                expires_at,
                started: Instant::now(),
                approved: false,
                receipts: Vec::new(),
                drafts: HashMap::new(),
            }));
            return Ok(result);
        }
        let grant = self
            .phone
            .as_mut()
            .filter(|g| g.locator == locator && g.who.same(&proof))
            .ok_or(Error::FORBIDDEN)?;
        if matches!(operation, Operation::Approve) && !grant.approved {
            grant.approved = true;
            return Ok(answer(json!({"applied":true})));
        }
        if !grant.approved {
            return Err(Error::FORBIDDEN);
        }
        match operation {
            Operation::Read => {
                if self.last.elapsed() >= Duration::from_secs(10)
                    || task.attention.is_some()
                    || !matches!(task.state, TaskState::Working | TaskState::Idle)
                {
                    return Err(Error::NOT_FOUND);
                }
                let form = Form {
                    locator: locator.clone(),
                    actions: grant.actions.clone(),
                    expires_at: grant.expires_at,
                    prompt_revision: self.prompt_revision,
                    idle: self.idle && !self.waiting,
                    steer_turn: self
                        .steer_turn
                        .clone()
                        .filter(|_| grant.actions.contains(&Timing::Steer)),
                };
                if !form.matches(&locator) {
                    return Err(Error::CONFLICT);
                }
                Ok(answer(form))
            }
            Operation::Send(s) => {
                if !s.valid()
                    || !grant.actions.contains(&s.timing)
                    || (grant.receipts.len() >= 32 && !grant.receipts.contains(&s.request_id))
                {
                    return Err(Error::FORBIDDEN);
                }
                let id = s.request_id.clone();
                let send = SendInput {
                    prompt_revision: s.prompt_revision,
                    target: self.target.clone(),
                    request_id: s.request_id,
                    timing: s.timing,
                    text: s.text,
                    steer_turn: s.steer_turn,
                };
                let result = self.exchange(
                    state,
                    db,
                    task,
                    Action::Send(send, Some(locator.grant_id)),
                    now,
                )?;
                let grant = self.phone.as_mut().ok_or(Error::FORBIDDEN)?;
                if !grant.receipts.contains(&id) {
                    grant.receipts.push(id);
                }
                Ok(result)
            }
            Operation::Receipt(id, cancel) => {
                if !grant.receipts.contains(&id) {
                    return Err(Error::NOT_FOUND);
                }
                let receipt = db
                    .input_status(
                        &InputKey {
                            subject: self.target.subject.clone(),
                            request_id: id.clone(),
                        },
                        now,
                        cancel,
                    )
                    .map_err(storage)?;
                if receipt.phase != Phase::Queued {
                    grant.drafts.remove(&id);
                }
                Ok(answer(receipt))
            }
            _ => Err(Error::CONFLICT),
        }
    }
}

#[cfg(all(test, not(feature = "paired-session-input")))]
#[tokio::test]
async fn default_hosts_do_not_register_paired_input_management() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let state = DaemonState::new(Default::default(), None, None);
    state.set_local_token("fixture-person".into());
    let local = crate::http::router(state);
    for op in ["selection", "prepare", "approve", "revoke"] {
        let req = Request::post(format!("/v2/paired-session-input/{op}"))
            .extension(ConnectInfo(Peer::Process(1)))
            .header("host", "127.0.0.1:7845")
            .header("authorization", "Bearer fixture-person")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(
            local.clone().oneshot(req).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[cfg(all(test, feature = "paired-session-input"))]
mod tests;
