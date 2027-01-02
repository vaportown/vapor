// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A local, person-controlled consumer of the host's public session events.
use super::{DaemonState, Guard, Origin, chapters, refusal};
use crate::{
    http::PrivateJson,
    trail::revisions::{self, Chapters},
};
use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use vapor_proto::chapters::{
    ChapterQuery, FAILED_TURN, INTERRUPTED_TURN, NOTICE_TURN, OVERSIZED_TURN, SummaryObservation,
};
use vapor_providers::mission_routing::SummaryCheck;
use vapor_search::{SearchIndex, history};
use vapor_store::{
    VaporStore,
    summaries::{
        automatic::{Approval, Choice, Fallback, Policy, Progress, Settings, Work},
        digest,
    },
};

#[path = "session_summary_check.rs"]
pub(crate) mod check;
#[path = "summary_opencode.rs"]
pub(crate) mod opencode;

pub(super) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/history/auto-summaries", get(status).post(update))
        .route("/v1/history/auto-summaries/models", get(models))
        .route(
            "/v1/history/auto-summaries/check",
            get(check::read).layer(axum::extract::DefaultBodyLimit::max(0)),
        )
        .route(
            "/v1/history/auto-summaries/selection",
            axum::routing::post(select),
        )
}

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Change {
    On {
        source: String,
        daily_fuel: u64,
        turn_fuel: u64,
        #[serde(default, deserialize_with = "supplied")]
        model: Option<String>,
        #[serde(default, deserialize_with = "supplied")]
        effort: Option<String>,
        #[serde(default, deserialize_with = "supplied")]
        fallbacks: Option<Vec<Fallback>>,
        #[serde(default, deserialize_with = "supplied")]
        host_id: Option<String>,
        #[serde(default, deserialize_with = "supplied")]
        revision: Option<u64>,
    },
    Off {
        #[serde(default, deserialize_with = "supplied")]
        host_id: Option<String>,
        #[serde(default, deserialize_with = "supplied")]
        revision: Option<u64>,
    },
}

// An omitted value selects the legacy default. An explicit null must
// never turn a conditional update into an unconditional one.
fn supplied<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

#[test]
fn explicit_null_cannot_remove_a_guard_or_replace_a_model_with_the_default() {
    for change in [
        json!({"action":"off","host_id":null,"revision":null}),
        json!({"action":"off","revision":null}),
        json!({"action":"on","source":"claude","daily_fuel":20,"turn_fuel":2,"model":null}),
        json!({"action":"on","source":"claude","daily_fuel":20,"turn_fuel":2,"effort":null}),
        json!({"action":"on","source":"all","daily_fuel":20,"turn_fuel":2,"fallbacks":null}),
    ] {
        assert!(serde_json::from_value::<Change>(change).is_err());
    }
}

struct Request {
    source: String,
    daily: u64,
    turn: u64,
    choice: Choice,
    fallbacks: Option<Vec<Fallback>>,
    check_catalog: bool,
    revision: Option<u64>,
}

impl Change {
    fn request(self, host: &str) -> Result<Request, StatusCode> {
        let (host_id, revision) = match &self {
            Self::On {
                host_id, revision, ..
            }
            | Self::Off { host_id, revision } => (host_id, *revision),
        };
        if host_id.is_some() != revision.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if host_id.as_deref().is_some_and(|h| h != host) {
            return Err(StatusCode::CONFLICT);
        }
        match self {
            Self::On {
                source,
                daily_fuel,
                turn_fuel,
                model,
                effort,
                fallbacks,
                ..
            } => {
                if vapor_proto::settings::SummarySources::parse(&source).is_none()
                    || !(1..=10_000).contains(&daily_fuel)
                    || !(1..=100.min(daily_fuel)).contains(&turn_fuel)
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                // Earlier clients opt in to Sonnet at low effort and can do
                // that before signing in. Explicit selections require a probe.
                let explicit = model.is_some() || effort.is_some();
                let default = Choice::default();
                if fallbacks.is_some()
                    && (revision.is_none() || model.is_none() || effort.is_none())
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let choice = Choice {
                    model: model.unwrap_or(default.model),
                    effort: effort.unwrap_or(default.effort),
                };
                let destinations = fallbacks.as_deref().unwrap_or_default();
                if (destinations != Fallback::WITH_FLASH
                    && !destinations.iter().all(|f| Fallback::SUPPORTED.contains(f)))
                    || !Fallback::valid(destinations, &source, &choice)
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                // A default preference can wait for a sign-in. Adding or
                // withdrawing fallback consent must also work while signed out.
                let check_catalog =
                    explicit && !(fallbacks.is_some() && choice == Choice::default());
                Ok(Request {
                    source,
                    daily: daily_fuel,
                    turn: turn_fuel,
                    choice,
                    fallbacks,
                    check_catalog,
                    revision,
                })
            }
            Self::Off { .. } => Ok(Request {
                source: "off".into(),
                daily: 0,
                turn: 0,
                choice: Choice::default(),
                fallbacks: None,
                check_catalog: false,
                revision,
            }),
        }
    }
}

// The picker may learn which models can run, never login names, profile
// directories, or executable paths. Probing a catalog sends no session text.
#[derive(serde::Serialize)]
struct Model {
    model: String,
    efforts: Vec<&'static str>,
}

#[derive(serde::Serialize)]
struct Catalog {
    host_id: String,
    availability: &'static str,
    models: Vec<Model>,
}

impl Catalog {
    fn offers(&self, choice: &Choice) -> bool {
        self.models
            .iter()
            .any(|m| choice.accepts(&m.model) && m.efforts.contains(&choice.effort.as_str()))
    }
}

#[tokio::test]
async fn summary_picker_distinguishes_a_session_limit_from_an_operator_hold() {
    use vapor_core::ranking::{LIMIT_SEEN, METER_LIMIT, hold_readiness};
    use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};
    let reset = DaemonState::now_secs() + 3600;
    for (readiness, expected) in [
        (
            AccountReadiness::Limited {
                resets_at_secs: Some(reset),
                reason: LIMIT_SEEN.into(),
            },
            "limited",
        ),
        (
            AccountReadiness::Limited {
                resets_at_secs: Some(reset),
                reason: METER_LIMIT.into(),
            },
            "limited",
        ),
        (hold_readiness("pause".into(), None), "unavailable"),
        (hold_readiness("pause".into(), Some(reset)), "unavailable"),
        (AccountReadiness::SignedOut, "sign_in"),
    ] {
        let state = DaemonState::new(Default::default(), None, None);
        let usage =
            matches!(&readiness, AccountReadiness::Limited { reason, .. } if reason == METER_LIMIT)
                .then_some(vapor_proto::UsageSnapshot {
                    observed_at_secs: reset - 3600,
                    five_hour: None,
                    weekly: Some(vapor_proto::QuotaWindow {
                        used: vapor_proto::BasisPoints::FULL,
                        resets_at_secs: Some(reset),
                        window_secs: 604_800,
                    }),
                    groups: vec![],
                    earned_reset_available: false,
                });
        state
            .upsert_account(AccountRecord {
                id: AccountId("claude:local".into()),
                provider: ProviderKind::Claude,
                readiness,
                label: "Local".into(),
                config_dir: None,
                pinned_host: None,
                host_id: None,
                usage,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
                facets: Default::default(),
            })
            .await
            .unwrap();
        let result = catalog(&state, SummaryCheck::Preview).await;
        assert!(result.models.is_empty());
        assert_eq!(result.availability, expected);
    }
}

async fn catalog(state: &DaemonState, check: SummaryCheck) -> Catalog {
    use vapor_proto::{AccountReadiness, ProviderKind};
    let accounts: Vec<_> = state
        .accounts()
        .await
        .into_iter()
        .filter(|a| {
            a.provider == ProviderKind::Claude && crate::trail::local_enrollment(a, state.host_id())
        })
        .collect();
    let mut result = Catalog {
        host_id: state.host_id().0.clone(),
        availability: "sign_in",
        models: vec![],
    };
    if state.allow_subscriptions().is_err() {
        result.availability = "unavailable";
        return result;
    }
    let now = DaemonState::now_secs();
    if accounts
        .iter()
        .all(|a| a.readiness == AccountReadiness::SignedOut)
    {
        return result;
    }
    result.availability = "unavailable";
    if !accounts.iter().any(|a| {
        a.readiness == AccountReadiness::Ready
            && !vapor_core::ranking::account_limit(a, now)
            && !vapor_providers::claude_usage::model_limit(a, Some("sonnet"), now)
    }) {
        if accounts.iter().any(|a| {
            use vapor_core::ranking::{LIMIT_SEEN, METER_LIMIT};
            !vapor_core::ranking::operator_hold(&a.readiness)
                && (matches!(&a.readiness, AccountReadiness::Limited { reason, .. }
                    if matches!(reason.as_str(), LIMIT_SEEN | METER_LIMIT))
                    || vapor_core::ranking::account_limit(a, now)
                    || vapor_providers::claude_usage::model_limit(a, Some("sonnet"), now))
        }) {
            result.availability = "limited";
        }
        return result;
    }
    let home = state.effective_home_dir();
    if let Ok(Ok(routes)) = crate::blocking::run(move || {
        vapor_providers::mission_routing::summary_routes(&home, &accounts, check)
    })
    .await
    {
        for route in routes {
            let mut levels = route.summary_efforts().peekable();
            if levels.peek().is_none() {
                continue;
            }
            if let Some(row) = result.models.iter_mut().find(|r| r.model == route.model) {
                for effort in levels {
                    if !row.efforts.contains(&effort) {
                        row.efforts.push(effort);
                    }
                }
            } else {
                result.models.push(Model {
                    model: route.model.clone(),
                    efforts: levels.collect(),
                });
            }
        }
    }
    if !result.models.is_empty() {
        result.availability = "ready";
    }
    result
}

async fn models(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
) -> Response {
    if let Some(r) = refusal(&state, &g, &h, peer) {
        return r;
    }
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(catalog(&state, SummaryCheck::Preview).await),
    )
        .into_response()
}

async fn status(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
) -> Response {
    settings(state, g, peer, h, None).await
}
async fn update(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
    PrivateJson(change): PrivateJson<Change>,
) -> Response {
    if matches!(
        change,
        Change::On {
            fallbacks: Some(_),
            ..
        }
    ) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    settings(state, g, peer, h, Some(change)).await
}
async fn select(
    State(state): State<DaemonState>,
    Extension(g): Extension<Arc<Guard>>,
    peer: Origin,
    h: HeaderMap,
    PrivateJson(change): PrivateJson<Change>,
) -> Response {
    settings(state, g, peer, h, Some(change)).await
}

#[derive(serde::Serialize)]
struct Status {
    #[serde(flatten)]
    policy: Policy,
    supported_fallbacks: &'static [Fallback],
    subscription_estimates: bool,
}

async fn settings(
    state: DaemonState,
    g: Arc<Guard>,
    peer: Origin,
    h: HeaderMap,
    change: Option<Change>,
) -> Response {
    if let Some(r) = refusal(&state, &g, &h, peer) {
        return r;
    }
    let Ok(db) = state.vapor_store() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let host = state.host_id().0.clone();
    let settings = match change.map(|c| c.request(&host)).transpose() {
        Ok(settings) => settings,
        Err(status) => return status.into_response(),
    };
    if let Some(edit) = &settings
        && edit.check_catalog
        && !catalog(&state, SummaryCheck::Confirm)
            .await
            .offers(&edit.choice)
    {
        return (
            StatusCode::CONFLICT,
            "The summary model or reasoning effort is unavailable.",
        )
            .into_response();
    }
    let result = crate::blocking::run(move || {
        let now = DaemonState::now_secs();
        match settings {
            Some(edit) => db.configure_summary_destinations(
                &host,
                Settings {
                    source: &edit.source,
                    daily: edit.daily,
                    turn: edit.turn,
                    choice: edit.choice,
                    expected_revision: edit.revision,
                },
                edit.fallbacks.as_deref(),
                now,
            ),
            None => db.auto_summary_status(&host, now),
        }
    })
    .await;
    match result {
        Ok(Ok(policy)) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(Status {
                subscription_estimates: policy.fallbacks.iter().any(Fallback::subscription),
                policy,
                supported_fallbacks: &Fallback::SUPPORTED,
            }),
        )
            .into_response(),
        Ok(Err(reason)) if reason == "Automatic summary settings changed" => {
            StatusCode::CONFLICT.into_response()
        }
        Ok(Err(reason)) if reason == "Invalid automatic summary settings" => {
            StatusCode::BAD_REQUEST.into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Whether the person kept this conversation in the history.
async fn admitted(state: &DaemonState, sid: &str) -> Result<bool, ()> {
    let path = state.database_path().map(|p| history::path(&p)).ok_or(())?;
    let host = state.host_id().0.clone();
    let sid = sid.to_owned();
    crate::blocking::run(move || {
        SearchIndex::open_history(&path, true)?.history_session_has_exclusions(&host, &sid)
    })
    .await
    .map_err(|_| ())?
    .map(|excluded| !excluded)
    .map_err(|_| ())
}

#[derive(serde::Deserialize)]
struct Row {
    turn: u32,
    exchange_id: String,
}

#[derive(serde::Deserialize)]
struct Chapter {
    first_turn: u32,
    last_turn: u32,
    turns: Option<Vec<Row>>,
}

#[derive(serde::Deserialize)]
struct Activity {
    source: String,
    chapters: Vec<Chapter>,
}

/// The turns of a conversation, as Trail's index has them.
async fn indexed(sid: &str) -> Option<Activity> {
    let bytes = revisions::chapters(
        &crate::trail::executable()?,
        sid,
        Chapters::Activity {
            digests: None,
            expand: Some(1),
        },
        4 * 1024 * 1024,
    )
    .await?;
    let report: Activity = serde_json::from_slice(&bytes).ok()?;
    (report.source == "indexed_activity"
        && report.chapters.len() <= 1
        && report
            .chapters
            .first()
            .is_none_or(|c| c.first_turn == 1 && c.last_turn <= 8192))
    .then_some(report)
}

pub(crate) const METADATA_BYTES: u64 = 64 * 1024;

async fn metadata(body: serde_json::Value) -> Option<serde_json::Value> {
    revisions::summary_input(&crate::trail::executable()?, &body, METADATA_BYTES).await
}

pub(crate) async fn current(state: &DaemonState, approval: &Approval) -> bool {
    bound(state, approval).await && admitted(state, &approval.session).await == Ok(true)
}

pub(crate) async fn bound(state: &DaemonState, approval: &Approval) -> bool {
    if state.allow_subscriptions().is_err() {
        return false;
    }
    let q = ChapterQuery {
        host_id: approval.job.host.clone(),
        task_id: approval.job.record.clone(),
        session_id: approval.binding.wrapper.clone(),
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    matches!(chapters::binding(state,&q).await,Ok(Some((row,sid))) if row==approval.binding && sid==approval.session)
}

/// Trail verifies local status positions without returning any content.
/// Only a completed turn within the selection limits can reach the helper.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Completed,
    Local(&'static str),
}

pub(crate) fn outcome(meta: &serde_json::Value) -> Option<Outcome> {
    if meta.get("segments").is_some() {
        return None;
    }
    match (meta["action"].as_str()?, meta["status"].as_str()?) {
        ("ready", "Completed") => Some(Outcome::Completed),
        ("oversized", "Completed") => Some(Outcome::Local(OVERSIZED_TURN)),
        ("terminal", "Interrupted") => Some(Outcome::Local(INTERRUPTED_TURN)),
        ("terminal", "Failed") => Some(Outcome::Local(FAILED_TURN)),
        ("terminal", "Notice") => Some(Outcome::Local(NOTICE_TURN)),
        _ => None,
    }
}

// A burst of public activity on an older conversation need not start Trail
// twice per event. Remember only a negative first-turn check for this worker.
// A hit can postpone a read, never authorize one. Recheck even after a quiet
// period so a correction to the first turn cannot strand an eligible session.
#[derive(Default)]
struct EarlierSessions(vapor_store::locks::Mutex<Vec<Earlier>>);

struct Earlier {
    sid: String,
    revision: u64,
    until: u64,
}

impl EarlierSessions {
    const WINDOW: u64 = 20;

    fn check_at(&self, sid: &str, revision: u64, now: u64) -> Option<u64> {
        let entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        entries.iter().find_map(|e| {
            (e.revision == revision
                && e.sid == sid
                && (1..=Self::WINDOW).contains(&e.until.saturating_sub(now)))
            .then_some(e.until)
        })
    }

    fn note(&self, sid: String, revision: u64, now: u64) {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let until = now.saturating_add(Self::WINDOW);
        entries.retain(|e| now < e.until && e.until <= until);
        // The two lanes can finish the same native conversation through
        // different wrappers. Keep the original deadline.
        if entries
            .iter()
            .any(|e| e.revision == revision && e.sid == sid)
        {
            return;
        }
        if entries.len() == 64 {
            entries.remove(0);
        }
        entries.push(Earlier {
            sid,
            revision,
            until,
        });
    }
}

// Read only metadata until both the *first* and the selected turn prove
// eligibility. A late index update cannot enroll a pre-existing conversation.
async fn advance(
    state: &DaemonState,
    db: &VaporStore,
    w: &Work,
    local_only: bool,
    earlier: &EarlierSessions,
) -> Option<Progress> {
    let q = ChapterQuery {
        host_id: w.host.clone(),
        task_id: w.record.clone(),
        session_id: None,
        expand: None,
        completion_only: false,
        timeline: None,
        earlier: None,
    };
    let (binding, sid) = chapters::binding(state, &q).await.ok()??;
    let Some(wrapper) = binding.wrapper.as_deref() else {
        return Some(Progress::Done);
    };
    if !w.policy.allows_provider(&binding.provider) || !admitted(state, &sid).await.ok()? {
        return Some(Progress::Done);
    }
    if let Some(at) = earlier.check_at(&sid, w.policy.revision(), DaemonState::now_secs()) {
        return Some(Progress::RecheckAt(at));
    }
    let report = indexed(&sid).await?;
    let rows = report.chapters.first()?.turns.as_ref()?;
    let n = crate::home::sessions::summarized_turns(state, &w.record, &sid).await?;
    let Some(row) = rows.get(n) else {
        return Some(Progress::Pending);
    };
    if n + 1 != row.turn as usize || rows.first()?.turn != 1 {
        return None;
    }
    let mut selected = None;
    for r in rows.first().filter(|_| n != 0).into_iter().chain([row]) {
        let meta =
            metadata(json!({"session_id":sid,"exchange_id":r.exchange_id,"metadata_only":true,"terminal_status":true}))
                .await?;
        if meta["action"] == "suppress" {
            return Some(Progress::Done);
        }
        outcome(&meta)?;
        if meta["session_id"] != sid
            || meta["exchange_id"] != r.exchange_id
            || meta["turn"] != r.turn
        {
            return None;
        }
        let started = meta["started_at_secs"].as_u64()?;
        if started <= w.policy.since {
            if r.turn == 1 && started != 0 {
                state.summary_checks().note(
                    w,
                    wrapper,
                    &sid,
                    SummaryObservation::EarlierConversation,
                );
                earlier.note(sid, w.policy.revision(), DaemonState::now_secs());
            }
            return Some(Progress::Done);
        }
        if started > DaemonState::now_secs() {
            return None;
        }
        selected = Some(meta);
    }
    let selected = selected?;
    // Do not select private text, lease a helper, or reserve fuel in the
    // second lane. An eligible call starts over with fresh consent and inputs.
    if local_only && outcome(&selected)? == Outcome::Completed {
        return Some(Progress::Deferred);
    }
    let grant = digest::request(
        &json!({"session_id":sid,"exchange_id":row.exchange_id,"source_revision":selected["source_revision"],
        "context":"session_chapter_summaries","retain":"local_summaries","vendors":w.policy.vendors(),"max_microfuel":w.policy.per_turn_microfuel}),
    )?;
    let wrapper = wrapper.to_owned();
    let report_session = sid.clone();
    let approval = Approval {
        job: w.clone(),
        binding,
        session: sid,
    };
    let successor = rows
        .get(n + 1)
        .filter(|r| r.turn == row.turn + 1)
        .map(|r| r.exchange_id.as_str());
    let (progress, result) = match crate::summary_writer::generate(
        state, db, approval, grant, selected, successor,
    )
    .await
    {
        Ok(outcome) if n + 1 < rows.len() => (Progress::Next, outcome),
        Ok(outcome) => (Progress::CaughtUp, outcome),
        Err(reason) => after_failure(reason)?,
    };
    state
        .summary_checks()
        .note(w, &wrapper, &report_session, result);
    if matches!(progress, Progress::Next | Progress::CaughtUp) {
        crate::home::sessions::summarized(state, &w.record).await;
    }
    Some(progress)
}

// The turn keeps its place in the queue only for a reason named here.
fn after_failure(reason: &str) -> Option<(Progress, SummaryObservation)> {
    Some(match reason {
        "budget" => (Progress::Capacity, SummaryObservation::WaitingForFuel),
        "price" | "helium-price" | QUOTE_UNAVAILABLE | QUOTE_EXCEEDED => {
            (Progress::Capacity, SummaryObservation::Unavailable)
        }
        "login" | "capacity" | "credits" | "meter" | "agy-plan" | "agy-profile"
        | "agy-extensions" => (Progress::Capacity, SummaryObservation::WaitingForCapacity),
        "model" => (Progress::Capacity, SummaryObservation::WaitingForModel),
        "source" | "predecessor" => return None,
        _ => (Progress::Done, SummaryObservation::Unavailable),
    })
}

// A failed price lookup must stay retryable. Only a definite above-cap
// quote for every available size can allow progress to a later turn.
pub(crate) const QUOTE_UNAVAILABLE: &str = "estimate";
pub(crate) const QUOTE_EXCEEDED: &str = "overestimate";

async fn finish(db: &VaporStore, work: Work, progress: Progress) {
    let now = DaemonState::now_secs();
    let store = db.clone();
    let _ = crate::blocking::run(move || store.finish_summary(&work, progress, now)).await;
}

// The hour can pass without a session event, even when the daily limit
// prevents the worker from taking a job. Only wake open screens on a change.
#[derive(Default)]
struct Delay {
    checked: Option<u64>,
    issue: Option<String>,
}

impl Delay {
    async fn check(&mut self, state: &DaemonState, db: &VaporStore, now: u64) {
        if self.checked.is_some_and(|at| now >= at && now - at < 60) {
            return;
        }
        self.checked = Some(now);
        let db = db.clone();
        let host = state.host_id().0.clone();
        if let Ok(Ok((_, issue))) =
            crate::blocking::run(move || db.summary_setting(&host, now)).await
            && issue != self.issue
        {
            self.issue = issue;
            crate::home::touch(state);
        }
    }
}

pub(crate) async fn worker(state: DaemonState) {
    let Ok(db) = state.vapor_store() else { return };
    let mut head = state.event_log().follow();
    // Hold at most one helper and one local read. Keep only queue references
    // for other calls so a slow helper cannot trigger repeated source reads.
    const MAX_DEFERRED: usize = 16;
    let mut calls = tokio::task::JoinSet::new();
    let mut active = String::new();
    let mut deferred = Vec::new();
    let earlier = Arc::new(EarlierSessions::default());
    let mut delay = Delay::default();
    loop {
        delay.check(&state, &db, DaemonState::now_secs()).await;
        if deferred.len() == MAX_DEFERRED {
            let _ = calls.join_next().await;
        } else {
            let _ = calls.try_join_next();
        }
        if calls.is_empty() {
            active.clear();
            for job in deferred.drain(..) {
                finish(&db, job, Progress::Deferred).await;
            }
        }
        let store = db.clone();
        let host = state.host_id().0.clone();
        let skip = active.clone();
        let reader = state.clone();
        let next = crate::blocking::run(move || {
            if reader.allow_subscriptions().is_err() {
                return Ok(None);
            }
            store.next_summary_except(&host, DaemonState::now_secs(), &skip)
        })
        .await;
        if let Ok(Ok(Some(work))) = next {
            if calls.is_empty() {
                active.clone_from(&work.record);
                let (state, db) = (state.clone(), db.clone());
                let earlier = earlier.clone();
                calls.spawn(async move {
                    let progress = advance(&state, &db, &work, false, &earlier)
                        .await
                        .unwrap_or(Progress::Pending);
                    finish(&db, work, progress).await;
                });
            } else {
                match advance(&state, &db, &work, true, &earlier)
                    .await
                    .unwrap_or(Progress::Pending)
                {
                    Progress::Deferred => deferred.push(work),
                    progress => finish(&db, work, progress).await,
                }
            }
            continue;
        }
        tokio::select! {
            _=calls.join_next(), if !calls.is_empty()=>{}
            update=head.changed()=>if update.is_err(){break},
            _=tokio::time::sleep(Duration::from_secs(2))=>{}
        }
    }
}

#[tokio::test]
async fn a_quiet_screen_learns_when_the_summary_warning_changes() {
    let home = crate::TempDir::new("summary-delay");
    let pool = home.join(".config/vapor/pool.json");
    std::fs::create_dir_all(pool.parent().unwrap()).unwrap();
    let state = DaemonState::load_or_new(Default::default(), Some(pool), None)
        .unwrap()
        .with_home_dir(home.to_owned());
    let db = state.vapor_store().unwrap();
    db.set_auto_summary(&state.host_id().0, "all", 20, 2, 1)
        .unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch(
        "UPDATE automatic_summary_options SET last_issue='price';
         INSERT INTO automatic_summary_queue(host,task,seq,due,queued)
         SELECT host,'task',1,120,60 FROM automatic_summaries;",
    )
    .unwrap();
    let mut screen = state.home_signal().subscribe();
    let mut delay = Delay::default();
    delay.check(&state, &db, 3600).await;
    assert!(!screen.has_changed().unwrap());
    delay.check(&state, &db, 3660).await;
    assert!(screen.has_changed().unwrap());
    screen.borrow_and_update();
    delay.check(&state, &db, 3720).await;
    assert!(!screen.has_changed().unwrap());
    raw.execute_batch("UPDATE automatic_summary_options SET last_issue='meter'")
        .unwrap();
    delay.check(&state, &db, 3780).await;
    assert!(screen.has_changed().unwrap());
    screen.borrow_and_update();
    raw.execute_batch("DELETE FROM automatic_summary_queue")
        .unwrap();
    delay.check(&state, &db, 3840).await;
    assert!(screen.has_changed().unwrap());
}

#[test]
fn unfinished_private_or_inconsistent_metadata_cannot_enroll_a_turn() {
    let mut row = json!({"action":"terminal", "status":"Interrupted"});
    assert!(matches!(outcome(&row), Some(Outcome::Local(s)) if s.contains("interrupted")));
    row["status"] = json!("Notice");
    assert_eq!(outcome(&row), Some(Outcome::Local(NOTICE_TURN)));
    assert!(!vapor_proto::chapters::has_original(NOTICE_TURN));
    row["status"] = json!("Failed");
    assert!(matches!(outcome(&row), Some(Outcome::Local(s)) if s.contains("failed")));
    row["status"] = json!("Completed");
    assert_eq!(outcome(&row), None);
    row["action"] = json!("oversized");
    assert_eq!(outcome(&row), Some(Outcome::Local(OVERSIZED_TURN)));
    row["segments"] = json!([]);
    assert_eq!(outcome(&row), None);
    row.as_object_mut().unwrap().remove("segments");
    row["action"] = json!("ready");
    assert_eq!(outcome(&row), Some(Outcome::Completed));
    row["segments"] = json!([]);
    assert_eq!(outcome(&row), None);
    for state in ["Notice", "Failed", "Interrupted", "Working", "Unknown"] {
        assert_eq!(outcome(&json!({"action":"ready","status":state})), None);
        assert_eq!(outcome(&json!({"action":"oversized","status":state})), None);
    }
    assert_eq!(
        outcome(&json!({"action":"suppress","status":"Failed"})),
        None
    );
}

#[test]
fn a_turn_keeps_its_place_while_no_login_can_write() {
    for reason in [
        "login",
        "capacity",
        "credits",
        "meter",
        "agy-plan",
        "agy-profile",
        "agy-extensions",
    ] {
        assert!(
            matches!(
                after_failure(reason),
                Some((Progress::Capacity, SummaryObservation::WaitingForCapacity))
            ),
            "{reason}"
        );
    }
    assert!(matches!(
        after_failure("helium-price"),
        Some((Progress::Capacity, SummaryObservation::Unavailable))
    ));
    assert!(matches!(
        after_failure("unqualified"),
        Some((Progress::Done, SummaryObservation::Unavailable))
    ));
}

#[test]
fn an_earlier_conversation_can_only_delay_its_own_repeated_checks() {
    let previous = EarlierSessions::default();
    let first = "claude:one";
    let next = "claude:two";
    // A visit to an older conversation is never evidence about a second
    // conversation in the same terminal, or about a replacement policy.
    assert_eq!(previous.check_at(first, 1, 10), None);
    previous.note(first.to_owned(), 1, 10);
    assert_eq!(previous.check_at(first, 1, 11), Some(30));
    assert_eq!(previous.check_at(next, 1, 11), None);
    assert_eq!(previous.check_at(first, 2, 11), None);
    previous.note(first.to_owned(), 1, 28);
    assert_eq!(previous.check_at(first, 1, 29), Some(30));
    // A new event cannot push the deadline out. A clock rollback, expiry,
    // or restart forces an authoritative read even for the same native ID.
    assert_eq!(previous.check_at(first, 1, 9), None);
    assert_eq!(previous.check_at(first, 1, 30), None);
    assert_eq!(EarlierSessions::default().check_at(first, 1, 11), None);
    for id in 0..64 {
        previous.note(format!("codex:{id}"), 1, 12);
    }
    assert_eq!(previous.check_at(first, 1, 13), None);
    assert_eq!(previous.check_at("codex:63", 1, 13), Some(32));
}

#[test]
fn explicit_fallback_updates_require_the_current_host_default_preference_and_order() {
    let request = |payload| {
        serde_json::from_value::<Change>(payload)
            .ok()?
            .request("host")
            .ok()
    };
    let valid = json!({"action":"on","source":"all","model":"sonnet","effort":"low",
        "host_id":"host","revision":0,"daily_fuel":20,"turn_fuel":2,"fallbacks":["codex","agy","opencode","deepseek-flash-zdr"]});
    let edit = request(valid.clone()).unwrap();
    assert!(
        !edit.check_catalog,
        "the preference can be saved before sign-in"
    );
    assert_eq!(edit.fallbacks.unwrap(), Fallback::SUPPORTED);
    let mut with_flash = valid.clone();
    with_flash["fallbacks"] = json!(["codex", "helium", "deepseek-flash-zdr"]);
    assert!(request(with_flash).is_some());
    for key in ["model", "effort", "host_id", "revision"] {
        let mut bad = valid.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(request(bad).is_none(), "{key}");
    }
    for (key, value) in [
        ("source", json!("claude")),
        ("model", json!("claude-sonnet-4-6")),
        ("effort", json!("medium")),
        ("host_id", json!("other")),
        ("fallbacks", json!(["opencode", "agy"])),
        ("fallbacks", json!(["codex", "helium"])),
        ("fallbacks", json!(["codex", "codex"])),
        ("fallbacks", json!(["openrouter"])),
        ("fallbacks", json!(["astra"])),
        ("fallbacks", json!(null)),
    ] {
        let mut bad = valid.clone();
        bad[key] = value;
        assert!(request(bad).is_none(), "{key}");
    }
    let mut clear = valid.clone();
    clear["fallbacks"] = json!([]);
    assert!(!request(clear).unwrap().check_catalog);
    let mut legacy = valid;
    legacy.as_object_mut().unwrap().remove("fallbacks");
    let existing = request(legacy).unwrap();
    assert!(existing.fallbacks.is_none());
    assert!(existing.check_catalog);
}
