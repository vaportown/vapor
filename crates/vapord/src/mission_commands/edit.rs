// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local person, exact Mission, separate proposal and confirmation. Never
//! dispatch the Mission or start a chat session from this endpoint.
use super::*;
#[cfg(test)]
mod tests;
use crate::mission_shadow::{helper_receipt, qualified_helper};
use serde_json::value::RawValue;
use std::time::{Duration, Instant};
use vapor_core::mission_routing::ModelFamily;
use vapor_proto::{
    SessionId,
    missions::{
        Mission,
        edit::{MAX_MICROFUEL, MAX_REQUEST, MAX_RESPONSE, Outcome, Reply, Request, TIMEOUT_SECS},
    },
};
use vapor_providers::digest::edit as helper;
use vapor_store::missions::edit::{Admission, Measurement};

#[derive(Clone)]
struct Person {
    state: DaemonState,
    guard: Arc<Guard>,
    headers: HeaderMap,
    peer: Peer,
}

impl Person {
    fn authorized(&self) -> bool {
        self.headers.get_all("authorization").iter().count() == 1
            && !self.headers.contains_key("vapor-acting-session")
            && crate::http::local_person_refusal(
                &self.state,
                &self.guard,
                &self.headers,
                Some(self.peer),
            )
            .is_none()
    }
    async fn current(&self) -> bool {
        let p = self.clone();
        crate::blocking::run(move || p.authorized())
            .await
            .unwrap_or(false)
    }
}

fn safe_fields(data: &Value) -> bool {
    match data {
        Value::String(s) => vapor_search::history::scrub(s) == *s,
        Value::Object(o) => o.values().all(safe_fields),
        Value::Array(a) => a.iter().all(safe_fields),
        _ => true,
    }
}

async fn checked(state: &DaemonState, data: Value, limit: usize) -> bool {
    serde_json::to_vec(&data).is_ok_and(|s| s.len() <= limit)
        && safe_fields(&data)
        && state
            .checked_document_data(data.clone(), limit)
            .await
            .is_ok_and(|v| v == data)
}

async fn available(state: &DaemonState, m: &Mission) -> bool {
    crate::routing_preview::project_directory(state, &m.brief.project, &m.brief.cwd)
        .await
        .is_ok_and(|p| p.to_str() == Some(&m.brief.cwd))
}

// A dropped HTTP response cannot cancel accounting or turn a reserved
// request into a second model call. Never retry a call with missing usage.
async fn preview(
    person: Person,
    db: VaporStore,
    r: Request,
    m: Mission,
    deadline: Instant,
) -> Option<Reply> {
    let state = &person.state;
    let input = helper::Input::new(&r, &m)?;
    if !checked(state, serde_json::to_value(input).ok()?, MAX_REQUEST).await {
        return None;
    }
    let trail = crate::trail::executable()?;
    let session = SessionId(format!("edit-{}", r.request_id));
    let (route, account, lease, headroom) =
        qualified_helper(state, &db, session, None, ModelFamily::Opus, MAX_MICROFUEL)
            .await
            .ok()?;
    let model = route.model.clone();
    let store = db.clone();
    let check = person.clone();
    let run = crate::blocking::run(move || {
        let now = DaemonState::now_secs();
        if !check.authorized()
            || deadline.saturating_duration_since(Instant::now()) <= Duration::from_secs(6)
        {
            return None;
        }
        let ticket = store
            .reserve_mission_edit(r.clone(), &route.model, headroom.quote, now)
            .ok()??;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_secs(6));
        let attempt = helper::Input::new(&r, &m)
            .map(|i| helper::run(&account, &route, &i, remaining))
            .unwrap_or_default();
        Some((ticket, attempt))
    })
    .await;
    let _ = state.release_lease(lease.token).await;
    let (ticket, attempt) = run.ok()??;
    let usage = if let Some(u) = attempt.usage {
        helper_receipt(&trail, &model, &u)
            .await
            .map(|(microfuel, basis)| Measurement { microfuel, basis })
    } else {
        None
    };
    let changes = if Instant::now() <= deadline
        && checked(state, json!(&attempt.changes), MAX_RESPONSE).await
    {
        attempt.changes
    } else {
        Vec::new()
    };
    crate::blocking::run(move || {
        db.finish_mission_edit(ticket, usage, changes, DaemonState::now_secs())
    })
    .await
    .ok()?
    .ok()
}

async fn dispatch(person: Person, r: Request, deadline: Instant) -> Option<Reply> {
    let state = &person.state;
    let caller = person.clone();
    let request = r.clone();
    let (db, m) = crate::blocking::run(move || {
        if !caller.authorized() {
            return None;
        }
        let db = caller.state.vapor_store().ok()?;
        let m = db
            .mission(&request.host, &request.id, DaemonState::now_secs())
            .ok()?;
        Some((db, m))
    })
    .await
    .ok()??;
    // A replay can refer to an older revision. The store returns its saved
    // receipt or stale. Only a fresh matching definition may be changed.
    let Some(m) = m else {
        return Some(r.reply(Outcome::Stale, 0));
    };
    if r.revision > m.revision {
        return Some(r.reply(Outcome::Stale, 0));
    }
    if r.matches(&m) && !available(state, &m).await {
        return None;
    }
    let caller = person.clone();
    let request = r.clone();
    let store = db.clone();
    let admission = crate::blocking::run(move || {
        if Instant::now() > deadline || !caller.authorized() {
            return None;
        }
        store.mission_edit(&request, DaemonState::now_secs()).ok()
    })
    .await
    .ok()??;
    match admission {
        Admission::Answer(reply) => Some(reply),
        Admission::Preview(m) => {
            // The task owns release and settlement even if the client closes.
            tokio::spawn(preview(person, db, r, *m, deadline))
                .await
                .ok()?
        }
    }
}

// spec[impl mission.edit.chat]
pub(super) async fn edit(
    (State(state), Extension(guard), headers, peer): Caller,
    Path(id): Path<String>,
    Query(target): Query<Target>,
    Json(raw): Json<Box<RawValue>>,
) -> Response {
    let Some(peer) = identified(peer) else {
        return refused(StatusCode::FORBIDDEN, "grant");
    };
    let person = Person {
        state,
        guard,
        headers,
        peer,
    };
    if !person.current().await {
        return refused(StatusCode::FORBIDDEN, "grant");
    }
    let Some(r) = parse(raw.get()) else {
        return refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid");
    };
    if id != r.id
        || r.host != person.state.host_id().0
        || target.host_id.is_some_and(|h| h != r.host)
    {
        return refused(StatusCode::NOT_FOUND, "host");
    }
    let limit = Duration::from_secs(TIMEOUT_SECS);
    let answer = tokio::time::timeout(
        limit,
        dispatch(person.clone(), r.clone(), Instant::now() + limit),
    )
    .await;
    if !person.current().await {
        return refused(StatusCode::FORBIDDEN, "grant");
    }
    let result = match answer {
        Ok(Some(reply)) if reply.valid_for(&r) => reply,
        Ok(None)
            if matches!(
                r.action,
                vapor_proto::missions::edit::Action::Preview { .. }
            ) =>
        {
            r.reply(Outcome::Unavailable, 0)
        }
        _ => r.reply(Outcome::Unsure, 0),
    };
    bounded(json!(&result))
}

fn bounded(data: Value) -> Response {
    if !serde_json::to_vec(&data).is_ok_and(|s| s.len() <= MAX_RESPONSE) {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "invalid");
    }
    (StatusCode::OK, Json(data))
}

fn parse(raw: &str) -> Option<Request> {
    if raw.len() > MAX_REQUEST || !raw.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str::<Request>(raw)
        .ok()
        .filter(Request::valid)
}
