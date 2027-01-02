// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Produce one scrubbed turn digest and chapter update under the person's approval.

use crate::{
    prompt_history::{
        automatic,
        chapter_reads::{BeforeInput, Reservation},
    },
    state::DaemonState,
    trail::revisions::{self, SourceRevision},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use vapor_core::{mission_routing::ModelFamily, secrets::redact_secrets};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, AcquireLeaseRequest, Lease, ProviderKind,
    SessionId, chapters::SummaryObservation,
};
use vapor_providers::{
    claude_usage::SummaryWindows,
    digest::{Attempt, Input},
    mission_routing::{self, ModelRoute},
};
use vapor_search::{
    SearchIndex,
    history::{self, ChapterText, DigestCommit, DigestSource, DigestState, DigestText},
};
use vapor_store::{
    VaporStore,
    summaries::{
        automatic::{Approval, Choice, Fallback, SummaryResult},
        digest::{CapacityQuote, Measured, Request, Reserved},
    },
};

#[path = "summary_fallback.rs"]
mod fallback;
#[path = "summary_limit.rs"]
mod limit;
pub(crate) use limit::NO_CHAPTER;
#[path = "summary_price.rs"]
mod pricing;

#[derive(Deserialize)]
struct Segment {
    prompt: Option<String>,
    final_reply: Option<String>,
    #[serde(default)]
    attachments: Vec<Attachment>,
}
#[derive(Deserialize)]
struct Attachment {
    id: String,
    kind: String,
    label: String,
}
impl Attachment {
    fn caption(&self) -> Result<String, &'static str> {
        if self.id.len() != 64
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !matches!(
                self.kind.as_str(),
                "image" | "video" | "document" | "audio" | "diagram"
            )
            || self.label.len() > 384
            || self.label.trim().is_empty()
            || self.label.chars().any(char::is_control)
        {
            return Err("source");
        }
        Ok(format!("[Attached {}: {}]", self.kind, self.label))
    }
}

// Trail supplies the original prompts. Remove Vapor's instructions before joining requests.
fn summary_request(segments: &[Segment]) -> String {
    segments
        .iter()
        .filter_map(|segment| segment.prompt.as_deref())
        .map(vapor_providers::recent::mission_request)
        .collect::<Vec<_>>()
        .join("\n")
}

fn excerpt(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    const GAP: &str = "\n[… middle omitted …]\n";
    let half = (limit - GAP.len()) / 2;
    let start = text.floor_char_boundary(half);
    let end = text.ceil_char_boundary(text.len() - half);
    format!("{}{GAP}{}", &text[..start], &text[end..])
}

// Each validated attachment supplies one scrubbed line. Keep the full label
// locally. Give each line room in the helper input, including the middle ones.
fn caption_context(captions: &str, limit: usize) -> String {
    if captions.len() <= limit {
        return captions.to_owned();
    }
    let mut out = String::from("Attached");
    let count = captions.lines().count();
    for (index, line) in captions.lines().enumerate() {
        let share = (limit - out.len()) / (count - index);
        let prefix = format!("\n{} ", index + 1);
        let compact = line
            .strip_prefix("[Attached ")
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(line);
        let room = share - prefix.len();
        out.push_str(&prefix);
        if compact.len() <= room {
            out.push_str(compact);
        } else {
            let end = compact.floor_char_boundary(room - '…'.len_utf8());
            out.push_str(&compact[..end]);
            out.push('…');
        }
    }
    out
}

fn local_preview(session_id: &str, answer: String, labels: String) -> String {
    if labels.is_empty() {
        answer
    } else if crate::trail::prefer_attachment_caption(session_id, &answer, true) {
        if answer.trim().is_empty() {
            labels
        } else {
            format!("{labels}\n{answer}")
        }
    } else {
        format!("{answer}\n{labels}")
    }
}

const SHORT_INPUT_BYTES: usize = 2048;

// The full scrubbed selection stays available to the local reader. Keep the
// question at the end and the initial request in the bounded provider input.
fn model_text(
    request: &str,
    response: &str,
    captions: &str,
    max_microfuel: u64,
) -> (String, String) {
    // Leave room for instructions and the chapter output. A smaller
    // excerpt never changes the actual reservation or authorized limit.
    let available = match max_microfuel {
        0..=1_000_000 => SHORT_INPUT_BYTES,
        1_000_001..=2_000_000 => 8192,
        _ => 32768,
    };
    excerpt_text(request, response, captions, available)
}

fn backup_excerpt(
    fallbacks: &[Fallback],
    selected_bytes: usize,
    request: &str,
    response: &str,
    captions: &str,
) -> Option<(String, String)> {
    (selected_bytes > SHORT_INPUT_BYTES && !fallbacks.is_empty())
        .then(|| excerpt_text(request, response, captions, SHORT_INPUT_BYTES))
}

fn excerpt_text(
    request: &str,
    response: &str,
    captions: &str,
    available: usize,
) -> (String, String) {
    // Short replies can use the spare space for complete captions. Even
    // at the smallest cap, 32 labels get at least 21 bytes per line.
    let spare = available.saturating_sub(request.len() + response.len() + 1);
    let labels = caption_context(captions, spare.max(available / 3));
    let remaining = available - labels.len() - 1;
    let request_max = remaining - response.len().min(remaining * 3 / 4);
    let prompt = excerpt(request, request_max);
    let mut answer = excerpt(response, remaining - prompt.len());
    if !labels.is_empty() {
        if !answer.is_empty() {
            answer.push('\n')
        }
        answer.push_str(&labels);
    }
    (prompt, answer)
}

#[derive(Deserialize)]
struct Selected {
    session_id: String,
    exchange_id: String,
    source_revision: String,
    previous_exchange_id: Option<String>,
    member_exchange_ids: Vec<String>,
    started_at_secs: u64,
    turn: u32,
    status: String,
    #[serde(default)]
    segments: Vec<Segment>,
}

impl Selected {
    fn record(&self, local_status: Option<&'static str>) -> DigestSource {
        DigestSource {
            session_id: self.session_id.clone(),
            exchange_id: self.exchange_id.clone(),
            source_revision: self.source_revision.clone(),
            previous_exchange_id: self.previous_exchange_id.clone(),
            member_exchange_ids: self.member_exchange_ids.clone(),
            local_status,
            started_at_secs: self.started_at_secs,
            turn: u64::from(self.turn),
            project: None,
        }
    }
}

async fn history_documents(path: &Path, body: &Value) -> Option<Value> {
    let data = serde_json::to_vec(body).ok()?;
    let mut cmd = tokio::process::Command::new(path);
    cmd.arg("history-documents");
    serde_json::from_slice(&revisions::pipe(cmd, Some(&data), 512 * 1024).await?).ok()
}

async fn history_op<T: Send + 'static>(
    path: &Path,
    work: impl FnOnce(SearchIndex) -> Result<T, String> + Send + 'static,
) -> Result<T, &'static str> {
    let path = path.to_owned();
    crate::blocking::run(move || work(SearchIndex::open_history(&path, true)?))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("withheld")
}

async fn source(job: &Job<'_>, metadata_only: bool) -> Result<Selected, &'static str> {
    let (path, grant) = (&job.path, &job.grant);
    let selection = json!({
        "session_id": grant.session_id,
        "exchange_id": grant.exchange_id,
        "metadata_only": metadata_only,
    });
    let v = revisions::summary_input::<Value>(path, &selection, 512 * 1024)
        .await
        .ok_or("source")?;
    let withdrawn = if v["action"] == "unavailable" && v["reason"] == "unknown_or_noncanonical_turn"
    {
        // Only a complete native reread can prove that this opaque ID disappeared.
        let refs = json!({"session_id":grant.session_id,"exchange_ids":[grant.exchange_id]});
        let report = history_documents(path, &refs).await.ok_or("source")?;
        report["session_id"] == grant.session_id
            && report["documents"].as_array().is_some_and(|rows| {
                rows.len() == 1
                    && rows[0]["exchange_id"] == grant.exchange_id
                    && rows[0]["action"] == "suppress"
            })
    } else {
        v["action"] == "suppress"
    };
    if withdrawn {
        crate::home::sessions::withdraw(
            job.state,
            grant.session_id.clone(),
            Some(grant.exchange_id.clone()),
        )
        .await
        .map_err(|_| "withheld")?;
        return Err("withheld");
    }
    if v["action"] != "ready" {
        return Err("source");
    }
    let ready: Selected = serde_json::from_value(v).map_err(|_| "source")?;
    if ready.session_id != grant.session_id
        || ready.exchange_id != grant.exchange_id
        || ready.status != "Completed"
        || ready.turn == 0
    {
        return Err("source");
    }
    if ready.source_revision != grant.source_revision {
        // Metadata alone invalidates summaries that included the old source. Sending
        // replacement prose to a provider needs a new revision-bound grant.
        let record = ready.record(None);
        let host = job.host.clone();
        history_op(&job.history, move |db| db.prepare_digest(&host, &record)).await?;
        return Err("source");
    }
    Ok(ready)
}

// A classification qualifies the prose in the approved digest only. It
// cannot authorize a follow-up or mark any Work request complete.
fn turn_label(outcome: vapor_proto::chapters::DigestOutcome, text: &str) -> String {
    use vapor_proto::chapters::{DigestOutcome, TURN_SUMMARY_CHARS};
    let label = match outcome {
        DigestOutcome::Asked => "Possible question",
        DigestOutcome::Partial => "Work remains",
        DigestOutcome::Stuck => "Blocked",
        DigestOutcome::Failed => "Failed",
        DigestOutcome::Done | DigestOutcome::Answered => "",
    };
    // Redact before shortening. Cutting a secret can hide its shape from the filter.
    let mut line = if label.is_empty() {
        cleaned(text)
    } else {
        cleaned(&format!("{label} · {text}"))
    };
    if let Some((end, _)) = line.char_indices().nth(TURN_SUMMARY_CHARS) {
        line.truncate(end);
        line.pop();
        line.push('…');
    }
    line
}

/// `text` without secrets and personal details. The filter for secrets runs first, because
/// the other one cuts a long text.
fn cleaned(text: &str) -> String {
    history::scrub(&redact_secrets(text))
}

// A login or quota reset can arrive after the last session event. Only defer
// before admission. An explicit hold, rejected model or bad receipt is not a
// reason to try a provider call again.
fn waiting_for_claude(accounts: &[AccountRecord], host: &vapor_proto::HostId, now: u64) -> bool {
    let mut local = false;
    let mut waiting = false;
    for account in accounts {
        if account.provider != ProviderKind::Claude
            || !crate::trail::local_enrollment(account, host)
        {
            continue;
        }
        local = true;
        if vapor_core::ranking::operator_hold(&account.readiness) {
            continue;
        }
        if account.readiness == AccountReadiness::Ready
            && !vapor_core::ranking::account_limit(account, now)
            && !vapor_providers::claude_usage::model_limit(account, Some("sonnet"), now)
        {
            return false;
        }
        waiting = true;
    }
    !local || waiting
}

/// The logins that may read what a session on the login `own` said. A separate login keeps that
/// to itself, and it reads nothing of the others.
fn readers(logins: &[AccountRecord], own: Option<&AccountId>) -> Vec<AccountRecord> {
    let own = own.and_then(|own| logins.iter().find(|login| login.id == *own));
    let may = logins.iter().filter(|login| login.takes_session_from(own));
    may.cloned().collect()
}

async fn qualified(
    state: &DaemonState,
    db: &VaporStore,
    grant: &Request,
    session_id: SessionId,
    own: Option<&AccountId>,
    choice: &Choice,
) -> Result<(ModelRoute, AccountRecord, Lease, Headroom), &'static str> {
    if !grant.vendors.contains(&ProviderKind::Claude) {
        return Err("unqualified");
    }
    qualified_helper(
        state,
        db,
        session_id,
        own,
        choice,
        ModelFamily::Sonnet,
        grant.max_microfuel,
    )
    .await
}

pub(crate) async fn qualified_helper(
    state: &DaemonState,
    db: &VaporStore,
    session_id: SessionId,
    own: Option<&AccountId>,
    choice: &Choice,
    family: ModelFamily,
    max_microfuel: u64,
) -> Result<(ModelRoute, AccountRecord, Lease, Headroom), &'static str> {
    state.allow_subscriptions().map_err(|_| "withdrawn")?;
    let fallback = family.provider() != ProviderKind::Claude;
    if fallback && *choice != Choice::default() {
        return Err("unqualified");
    }
    let all = state.accounts().await;
    let mut accounts = readers(&all, own);
    if family.provider() == ProviderKind::Antigravity {
        // Resolve ownership in the full pool before any reader or
        // readiness filter could make a different slot look available.
        let owner = vapor_providers::antigravity::local_owner(
            all.iter(),
            Some(state.host_id()),
            &crate::state::local_hostname(),
        )
        .map(|row| &row.id);
        accounts.retain(|a| a.provider != ProviderKind::Antigravity || Some(&a.id) == owner);
        if let Some(row) = accounts.iter_mut().find(|a| Some(&a.id) == owner)
            && row.active_sessions == 0
            && row.readiness == AccountReadiness::Ready
        {
            let home = state.effective_home_dir();
            let enrolled = row.clone();
            let profile = crate::blocking::run(move || fallback::shared_profile(&home, &enrolled))
                .await
                .ok()
                .flatten()
                .ok_or("agy-profile")?;
            if row.config_dir.is_none() {
                row.config_dir = Some(
                    profile
                        .into_os_string()
                        .into_string()
                        .map_err(|_| "agy-profile")?,
                );
            }
        }
    }
    // The last usable login can disappear while Trail is reading the turn.
    // Classify the same pool snapshot that supplies the route candidates.
    if !fallback && waiting_for_claude(&accounts, state.host_id(), DaemonState::now_secs()) {
        return Err("login");
    }
    let mut candidates = Vec::new();
    let mut unconfirmed_plan = false;
    for account in mission_routing::local_catalogs(
        &accounts,
        Some(state.host_id()),
        &crate::state::local_hostname(),
    ) {
        if account.provider != family.provider() {
            continue;
        }
        // Resolve the owner of a shared login before filtering the pool.
        // Do not even ask for a fallback catalog on a busy or unverified seat.
        if fallback {
            if account.active_sessions != 0 {
                continue;
            }
            let Some(meter) = state.helper_capacity_binding(&account.id, None).await else {
                unconfirmed_plan |= account.provider == ProviderKind::Antigravity
                    && account.readiness == AccountReadiness::Ready
                    && account.usage.is_some();
                continue;
            };
            if let Err(why) = fallback::check_meter(account, &meter, DaemonState::now_secs()) {
                unconfirmed_plan |= why == "agy-plan";
                continue;
            }
        }
        candidates.push(account.clone());
    }
    if fallback && candidates.is_empty() {
        if unconfirmed_plan {
            return Err("agy-plan");
        }
        // A missing, signed-out, or paused backup must not replace the
        // reason Claude couldn't write with a wait for capacity.
        let busy = accounts.iter().any(|account| {
            fallback::capacity_may_return(account, state.host_id(), &[family.provider()])
        });
        return Err(if busy { "capacity" } else { "unqualified" });
    }
    let waiting = if candidates
        .iter()
        .any(|a| a.readiness == AccountReadiness::Ready)
    {
        "model"
    } else {
        "unqualified"
    };
    let home = state.effective_home_dir();
    let routes = crate::blocking::run(move || {
        if fallback {
            return mission_routing::fallback_summary_routes(&home, &candidates, family);
        }
        let check = mission_routing::SummaryCheck::Confirm;
        mission_routing::summary_routes(&home, &candidates, check)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(waiting)?;
    // Partition once, retaining catalog order within each group. Try
    // unused logins before waiting for proof from an open terminal.
    let (free, shared): (Vec<_>, Vec<_>) = routes.into_iter().partition(|route| {
        accounts
            .iter()
            .any(|a| a.id == route.account_id && a.active_sessions == 0)
    });
    let mut blocked = None;
    let mut skips = Vec::new();
    for mut route in free.into_iter().chain(shared) {
        if family == ModelFamily::Sonnet {
            if !choice.accepts(&route.model) || !route.summary_efforts().any(|e| e == choice.effort)
            {
                continue;
            }
            route.effort.clone_from(&choice.effort);
        }
        blocked.get_or_insert("capacity");
        let Some(account) = accounts
            .iter()
            .find(|a| a.id == route.account_id && route.matches_account(a))
        else {
            continue;
        };
        // The catalog accepts a hostname or "local" as well as the
        // installation ID. Only use a pin we verified on this same row.
        if !crate::trail::local_enrollment(account, state.host_id()) {
            continue;
        }
        if let Err(why) = headroom(state, db, account, &route, max_microfuel, None).await {
            blocked = Some(why);
            continue;
        }
        if fallback && let Err(skip) = fallback::preflight(account, &route, max_microfuel).await {
            skips.push(skip);
            continue;
        }
        let req = AcquireLeaseRequest {
            session_id: session_id.clone(),
            host_id: account
                .pinned_host
                .as_ref()
                .unwrap_or(state.host_id())
                .clone(),
            provider: family.provider(),
            tier: family.tier(),
            exclude_accounts: all
                .iter()
                .filter(|a| a.id != account.id)
                .map(|a| a.id.clone())
                .collect(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 120,
        };
        let Some(lease) = state.acquire_lease(req).await.ok().flatten() else {
            continue;
        };
        if lease.account_id == account.id {
            match headroom(state, db, account, &route, max_microfuel, Some(lease.token)).await {
                Ok(available) => return Ok((route, account.clone(), lease, available)),
                Err(why) => blocked = Some(why),
            }
        }
        let _ = state.release_lease(lease.token).await;
    }
    Err(fallback::why_blocked(blocked.unwrap_or(waiting), &skips))
}

pub(crate) struct Headroom {
    reference: pricing::Reference,
    meter: crate::trail::Capacity,
    pub(crate) quote: CapacityQuote,
}

async fn headroom(
    state: &DaemonState,
    db: &VaporStore,
    account: &AccountRecord,
    route: &ModelRoute,
    max: u64,
    token: Option<vapor_proto::LeaseToken>,
) -> Result<Headroom, &'static str> {
    let meter = state
        .helper_capacity_binding(&account.id, token)
        .await
        .ok_or("meter")?;
    let observed = meter.at;
    if account.provider == ProviderKind::Claude {
        if !route.matches_meter(&meter.identity.key, meter.identity.plan.as_deref()) {
            return Err("meter");
        }
    } else {
        fallback::check_meter(account, &meter, DaemonState::now_secs())?;
    }
    let limit = SummaryLimit {
        usage: account.usage.as_ref().ok_or("meter")?,
        plan: meter.identity.plan.as_deref().ok_or("meter")?,
        windows: meter.windows,
        max,
    };
    let path = crate::trail::executable().ok_or("meter")?;
    let db = db.clone();
    let host = state.host_id().0.clone();
    let quote = crate::blocking::run(move || db.summary_capacity(&host, observed))
        .await
        .map_err(|_| "meter")?
        .map_err(|_| "meter")?;
    // Leave at least the same allowance for interactive work after this call.
    let fuel = max
        .checked_mul(2)
        .and_then(|v| v.checked_add(quote.charged_since))
        .ok_or("capacity")? as f64
        / 1_000_000.0;
    let (reference, fit) = pricing::forecast(
        &path,
        &meter.identity.key,
        fuel,
        account.provider,
        &route.model,
    )
    .await?;
    let now = DaemonState::now_secs();
    let fits = match account.provider {
        ProviderKind::Claude => helper_fits(&fit, quote, now, &limit),
        _ => fallback::matches_report(account, limit.plan, &fit, quote, max, now),
    };
    let fits = fits
        && state
            .helper_capacity_binding(&account.id, token)
            .await
            .as_ref()
            == Some(&meter);
    fits.then_some(Headroom {
        meter,
        quote,
        reference,
    })
    .ok_or("capacity")
}

struct SummaryLimit<'a> {
    usage: &'a vapor_proto::UsageSnapshot,
    plan: &'a str,
    windows: Option<SummaryWindows>,
    max: u64,
}

// A new login has no calibrated fuel conversion. For small automatic summaries
// use the live subscription bars, counting all local helper charges since the
// reading. Keep a second call's allowance free for interactive work. A price,
// a complete native meter and a matching Trail report are all required.
impl SummaryLimit<'_> {
    fn has_room(&self, quote: CapacityQuote) -> bool {
        self.usage.observed_at_secs == quote.observed_at
            && self
                .usage
                .five_hour
                .as_ref()
                .is_none_or(|w| w.used.0 <= 9_000)
            && self.usage.weekly.as_ref().is_none_or(|w| w.used.0 <= 9_500)
    }

    fn permits_sparse(&self, buckets: &[&Value], quote: CapacityQuote) -> bool {
        const TWO_FUEL: u64 = 2_000_000;
        match self.windows {
            Some(SummaryWindows::SessionAndWeek) if self.usage.five_hour.is_some() => {}
            Some(SummaryWindows::WeeklyOnly(reset))
                if self.usage.five_hour.is_none()
                    && self.usage.weekly.as_ref().and_then(|w| w.resets_at_secs) == Some(reset) => {
            }
            _ => return false,
        }
        if !(1..=TWO_FUEL).contains(&self.max)
            || quote.charged_since > TWO_FUEL
            || self
                .usage
                .groups
                .iter()
                .any(|g| g.name != "fable" || g.models != ["fable"])
        {
            return false;
        }
        let required = (2 * self.max + quote.charged_since) as f64 / 1_000_000.0;
        self.covers(buckets, |b| {
            b["fit"] == "yes" || (b["fit"] == "unknown" && enough_fuel(b, required))
        })
    }

    // Trail can omit a window whose reset is missing. Even a calibrated fit
    // needs to cover every shared limit on the login's current plan.
    fn covers(&self, buckets: &[&Value], fits: impl Fn(&Value) -> bool) -> bool {
        let matches = |name: &str, meter: &vapor_proto::QuotaWindow| {
            buckets.iter().any(|b| {
                b["provider"] == "anthropic"
                    && b["bucket"] == name
                    && b["model_scope"] == "shared"
                    && b["historical_plan"] == false
                    && b["conflicting_plan"] == false
                    && b["used_percent"].as_f64() == Some(f64::from(meter.used.0) / 100.0)
                    && b["resets_at"].as_u64() == meter.resets_at_secs
                    && fits(b)
            })
        };
        buckets.len() == 1 + usize::from(self.usage.five_hour.is_some())
            && self
                .usage
                .weekly
                .as_ref()
                .is_some_and(|w| matches("weekly", w))
            && self
                .usage
                .five_hour
                .as_ref()
                .is_none_or(|w| matches("primary", w))
    }
}

// A sparse history has no interval. When Trail supplies one, even with
// unattributed movement, the request must fit its lower end.
fn enough_fuel(bucket: &Value, required: f64) -> bool {
    let Some(held_out) = bucket["validation"]["held_out"].as_u64() else {
        return false;
    };
    match bucket.get("fuel_range_at_observation") {
        Some(Value::Null) => held_out < 3,
        Some(Value::Array(range)) => matches!(range.as_slice(), [low, high]
            if low.as_f64().zip(high.as_f64()).is_some_and(|(l, h)| required <= l && l <= h)),
        _ => false,
    }
}

fn helper_fits(fit: &Value, quote: CapacityQuote, now: u64, limit: &SummaryLimit<'_>) -> bool {
    let Some(applicable) = current_buckets(fit, limit.plan, quote, now) else {
        return false;
    };
    if !limit.has_room(quote) {
        return false;
    }
    match fit["fit"].as_str() {
        Some("yes") => limit.covers(&applicable, |b| b["fit"] == "yes"),
        Some("unknown") => limit.permits_sparse(&applicable, quote),
        _ => false,
    }
}

fn current_buckets<'a>(
    fit: &'a Value,
    plan: &str,
    quote: CapacityQuote,
    now: u64,
) -> Option<Vec<&'a Value>> {
    let buckets = fit["buckets"].as_array()?;
    let applicable: Vec<_> = buckets
        .iter()
        .filter(|b| b["historical_plan"] != true && b["model_scope"] != "inapplicable")
        .collect();
    if applicable.is_empty()
        || fit["has_reference_price"] != true
        || fit["conflicting_observations"] != 0
        || !applicable.iter().all(|b| {
            b["stale"] == false
                && b["plan"] == plan
                && b["observed_at"].as_u64() == Some(quote.observed_at)
                && b["resets_at"].as_u64().is_some_and(|n| n > now)
        })
    {
        return None;
    }
    Some(applicable)
}

#[test]
fn automatic_summaries_can_start_with_native_headroom_before_calibration() {
    use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
    let observed = 1_800_000_000;
    let quote = CapacityQuote {
        observed_at: observed,
        charged_since: 0,
    };
    let window = |used, window_secs| QuotaWindow {
        used: BasisPoints(used),
        resets_at_secs: Some(observed + window_secs),
        window_secs,
    };
    let meter = UsageSnapshot {
        observed_at_secs: observed,
        five_hour: Some(window(3200, 18_000)),
        weekly: Some(window(5400, 604_800)),
        groups: Vec::new(),
        earned_reset_available: false,
    };
    let bucket = |name: &str, window: &QuotaWindow| {
        json!({
            "provider":"anthropic", "bucket":name, "plan":"max_20x", "used_percent":window.used.0 / 100,
            "resets_at":window.resets_at_secs, "historical_plan":false, "model_scope":"shared",
            "observed_at":observed, "fit":"unknown", "conflicting_plan":false, "stale":false,
            "fuel_range_at_observation":null, "validation":{"spans":0,"held_out":0},
        })
    };
    let report = json!({
        "has_reference_price":true, "fit":"unknown", "conflicting_observations":0,
        "buckets":[bucket("primary",meter.five_hour.as_ref().unwrap()), bucket("weekly",meter.weekly.as_ref().unwrap())],
    });
    let both = Some(SummaryWindows::SessionAndWeek);
    let week = Some(SummaryWindows::WeeklyOnly(observed + 604_800));
    let fits = |report: &Value, usage: &UsageSnapshot, windows, max, charged_since| {
        helper_fits(
            report,
            CapacityQuote {
                charged_since,
                ..quote
            },
            observed + 1,
            &SummaryLimit {
                usage,
                plan: "max_20x",
                windows,
                max,
            },
        )
    };
    // The display parser keeps the first reading. A conflicting native
    // section must not qualify a call even if Trail echoes those two bars.
    let native = |tail: &str| {
        let text = format!(
            "Current session: 32% used · resets 1pm (UTC)\nCurrent week (all models): 54% used · resets Wed at 3pm (UTC){tail}"
        );
        let raw = json!({"type":"result","subtype":"success","is_error":false,"num_turns":0,
            "duration_api_ms":0,"total_cost_usd":0,"result":text});
        let parsed =
            vapor_providers::claude_usage::parse_claude_usage_json(&raw.to_string(), 1_795_521_600)
                .unwrap();
        let usage = &parsed.snapshot;
        let mut echoed = report.clone();
        for (i, window) in [
            usage.five_hour.as_ref().unwrap(),
            usage.weekly.as_ref().unwrap(),
        ]
        .iter()
        .enumerate()
        {
            echoed["buckets"][i]["observed_at"] = json!(usage.observed_at_secs);
            echoed["buckets"][i]["resets_at"] = json!(window.resets_at_secs.unwrap());
        }
        helper_fits(
            &echoed,
            CapacityQuote {
                observed_at: usage.observed_at_secs,
                ..quote
            },
            usage.observed_at_secs + 1,
            &SummaryLimit {
                usage,
                plan: "max_20x",
                windows: parsed.summary_windows,
                max: 2_000_000,
            },
        )
    };
    assert!(native(""));
    assert!(
        !native("\nCurrent session: 100% used"),
        "ambiguous session quota"
    );
    let permitted = |report: &Value| fits(report, &meter, both, 2_000_000, 0);
    assert!(permitted(&report));
    assert!(!fits(&report, &meter, None, 2_000_000, 0));
    assert!(!fits(&report, &meter, both, 2_000_001, 0));
    assert!(!fits(&report, &meter, both, 2_000_000, 2_000_001));
    for (path, value) in [
        ("/fit", json!("no")),
        ("/has_reference_price", json!(false)),
        ("/conflicting_observations", json!(1)),
        ("/buckets/0/fit", json!("no")),
        ("/buckets/0/plan", json!("max_5x")),
        ("/buckets/0/stale", json!(true)),
        ("/buckets/0/model_scope", json!("unknown")),
        ("/buckets/0/observed_at", json!(observed - 1)),
        ("/buckets/0/conflicting_plan", json!(true)),
        ("/buckets/1/used_percent", json!(55)),
        ("/buckets/1/resets_at", json!(observed)),
        ("/buckets/1/fuel_range_at_observation", json!([3, 400])),
        ("/buckets/1/fuel_range_at_observation", json!([6, 1])),
        ("/buckets/1/validation", Value::Null),
    ] {
        let mut bad = report.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(!permitted(&bad), "{path}");
    }
    let mut short = report.clone();
    short["buckets"].as_array_mut().unwrap().remove(0);
    let calibrated = |mut report: Value| {
        report["fit"] = json!("yes");
        for bucket in report["buckets"].as_array_mut().unwrap() {
            bucket["fit"] = json!("yes");
        }
        report
    };
    let complete = calibrated(report.clone());
    assert!(fits(&complete, &meter, both, 3_000_000, 0));
    let only_week = calibrated(short.clone());
    assert!(
        !permitted(&only_week),
        "an estimate for the week alone cannot cover the session limit"
    );
    let mut extra = complete.clone();
    let mut previous = complete["buckets"][0].clone();
    previous["plan"] = json!("max_5x");
    previous["fit"] = json!("no");
    previous["historical_plan"] = json!(true);
    extra["buckets"].as_array_mut().unwrap().push(previous);
    assert!(permitted(&extra));
    extra["buckets"][2] = complete["buckets"][0].clone();
    assert!(!permitted(&extra), "a shared meter appears twice");
    for (field, value) in [
        ("plan", json!("max_5x")),
        ("conflicting_plan", json!(true)),
        ("historical_plan", json!(true)),
        ("provider", json!("openai")),
        ("model_scope", json!("unknown")),
        ("bucket", json!("weekly")),
        ("used_percent", json!(31)),
        ("resets_at", json!(observed + 100)),
        ("fit", json!("unknown")),
    ] {
        let mut bad = complete.clone();
        bad["buckets"][0][field] = value;
        assert!(!permitted(&bad), "{field}");
    }
    let mut weekly = meter.clone();
    weekly.five_hour = None;
    assert!(fits(&only_week, &weekly, week, 3_000_000, 0));
    assert!(
        !permitted(&short),
        "a partial report cannot replace the native reading"
    );
    assert!(!fits(&short, &weekly, both, 2_000_000, 0));
    assert!(fits(&short, &weekly, week, 2_000_000, 0));
    assert!(!fits(&short, &weekly, None, 2_000_000, 0));
    short["buckets"][0]["fuel_range_at_observation"] = json!([5, 400]);
    assert!(fits(&short, &weekly, week, 2_000_000, 1_000_000));
    assert!(!fits(&short, &weekly, week, 2_000_000, 1_000_001));
    for (i, used) in [(0, 91), (1, 96)] {
        let mut high = meter.clone();
        let mut high_report = report.clone();
        high_report["buckets"][i]["used_percent"] = json!(used);
        let window = if i == 0 {
            &mut high.five_hour
        } else {
            &mut high.weekly
        };
        window.as_mut().unwrap().used = BasisPoints(used * 100);
        assert!(!fits(&high_report, &high, both, 2_000_000, 0));
        high_report["fit"] = json!("yes");
        for b in high_report["buckets"].as_array_mut().unwrap() {
            b["fit"] = json!("yes");
        }
        assert!(
            !fits(&high_report, &high, both, 2_000_000, 0),
            "a fuel estimate cannot override the usage bar"
        );
        (if i == 0 {
            &mut high.five_hour
        } else {
            &mut high.weekly
        })
        .as_mut()
        .unwrap()
        .used = BasisPoints((used - 1) * 100);
        high_report["buckets"][i]["used_percent"] = json!(used - 1);
        assert!(fits(&high_report, &high, both, 2_000_000, 0));
    }
}

// A useful turn can keep the previous chapter when no boundary is known.
enum Publication {
    EstimateLimit,
    Cached,
    Turn,
    Chapter,
}

struct Job<'a> {
    state: &'a DaemonState,
    db: &'a VaporStore,
    approval: Approval,
    grant: Request,
    path: PathBuf,
    history: PathBuf,
    host: String,
}

impl Job<'_> {
    /// Where the session runs that the summary is about.
    fn login(&self) -> Option<AccountId> {
        self.state.get_task(&self.approval.job.record)?.account_id
    }

    async fn verify_context(
        &self,
        record: &DigestSource,
        generation: u64,
        previous: u64,
    ) -> Result<(), &'static str> {
        let host = self.host.clone();
        let sid = record.session_id.clone();
        let rows = history_op(&self.history, move |db| db.digest_lane(&host, &sid))
            .await?
            .ok_or("withheld")?;
        if rows.len() as u64 + 1 != record.turn
            || rows.last().map_or(0, |r| r.revision) != previous
            || rows.last().map(|r| r.exchange_id.as_str()) != record.previous_exchange_id.as_deref()
        {
            return Err("source");
        }
        let mut proof: Vec<_> = rows
            .into_iter()
            .map(|r| SourceRevision {
                exchange_id: r.exchange_id,
                expected_revision: r.source_revision,
                digest_revision: r.revision,
            })
            .collect();
        proof.push(SourceRevision {
            exchange_id: record.exchange_id.clone(),
            expected_revision: record.source_revision.clone(),
            digest_revision: 0,
        });
        if !revisions::verify(&self.path, &record.session_id, &proof).await {
            return Err("source");
        }
        let host = self.host.clone();
        let record = record.clone();
        let check = history_op(&self.history, move |db| db.prepare_digest(&host, &record)).await?;
        match check {
            DigestState::Ready {
                generation: now,
                expected_previous_revision: prev,
                ..
            } if now == generation && prev == previous => Ok(()),
            DigestState::Withheld => Err("withheld"),
            _ => Err("source"),
        }
    }

    fn selection(selected: Selected) -> Result<(String, String, String), &'static str> {
        let prompt = summary_request(&selected.segments);
        let (mut answers, mut captions) = (Vec::new(), Vec::new());
        for segment in selected.segments {
            if let Some(s) = segment.final_reply {
                answers.push(s)
            }
            for a in segment.attachments {
                if captions.len() >= 32 {
                    return Err("source");
                }
                captions.push(a.caption()?);
            }
        }
        let prompt = cleaned(&prompt);
        let answer = cleaned(&answers.join("\n"));
        let labels = cleaned(&captions.join("\n"));
        if labels.lines().count() != captions.len()
            || prompt.trim().is_empty()
            || (answer.trim().is_empty() && labels.trim().is_empty())
        {
            return Err("withheld");
        }
        Ok((prompt, answer, labels))
    }

    async fn produce(&self, successor: Option<&str>) -> Result<Publication, &'static str> {
        if !automatic::current(self.state, &self.approval).await {
            return Err("withdrawn");
        }
        let meta = source(self, true).await?;
        if meta.started_at_secs <= self.approval.job.policy.since
            || meta.started_at_secs > DaemonState::now_secs()
        {
            return Err("withdrawn");
        }
        let record = meta.record(None);
        let host = self.host.clone();
        let key = record.clone();
        let prep = history_op(&self.history, move |db| db.prepare_digest(&host, &key)).await?;
        let (generation, prev, current, old) = match prep {
            DigestState::Cached => return Ok(Publication::Cached),
            DigestState::Withheld => return Err("withheld"),
            DigestState::PendingPredecessor => return Err("predecessor"),
            DigestState::Ready {
                generation,
                expected_previous_revision,
                current_chapter_summary,
                previous_chapter_summary,
            } => (
                generation,
                expected_previous_revision,
                current_chapter_summary.unwrap_or_default(),
                previous_chapter_summary.unwrap_or_default(),
            ),
        };
        // Wait using metadata only. Re-read the pool at admission after opening
        // the turn, so a login change during the read cannot authorize a call.
        if self.fallbacks().is_empty()
            && waiting_for_claude(
                &readers(&self.state.accounts().await, self.login().as_ref()),
                self.state.host_id(),
                DaemonState::now_secs(),
            )
        {
            return Err("login");
        }
        let selected = source(self, false).await?;
        let (prompt, answer, labels) = Self::selection(selected)?;
        let (model_request, model_answer) =
            model_text(&prompt, &answer, &labels, self.grant.max_microfuel);
        // Build both sizes from the same verified source so every
        // caption gets its share. Neither replaces the local preview.
        let smaller = backup_excerpt(
            self.fallbacks(),
            model_request.len() + model_answer.len(),
            &prompt,
            &answer,
            &labels,
        );
        // Keep the local preview independent of helper truncation.
        let preview = local_preview(&self.grant.session_id, answer, labels);
        let missing_chapter = current == limit::NO_CHAPTER;
        let current = cleaned(limit::chapter_input(&current));
        let old = cleaned(limit::chapter_input(&old));
        let session_id = format!(
            "system-summary-{}-{}",
            self.grant.exchange_id, self.grant.source_revision
        );
        let input = Input {
            turn: meta.turn,
            previous_chapter: &old,
            current_chapter: &current,
            request: &model_request,
            response: &model_answer,
        };
        let abbreviated = smaller.as_ref().map(|(request, response)| Input {
            request,
            response,
            ..input
        });
        let selection = match self
            .choose(SessionId(session_id), &input, abbreviated.as_ref())
            .await
        {
            Err(automatic::QUOTE_EXCEEDED) => {
                let next = successor.ok_or(automatic::QUOTE_EXCEEDED)?;
                return self
                    .note_estimate_limit(next, record, generation, prev)
                    .await;
            }
            other => other?,
        };
        let fallback::Receipt {
            mut attempt,
            charge,
        } = self
            .dispatch(selection, &record, (generation, prev), (&prompt, &preview))
            .await?;
        let usage = attempt.usage.take();
        let (amount, basis) = match charge {
            fallback::Charge::Subscription(reference) => {
                let usage = usage.ok_or("usage")?;
                reference.price(&self.path, &usage).await.ok_or("usage")?
            }
            // A router receipt (including a definitive refusal at zero)
            // settles the hold even when there is no publishable answer.
            fallback::Charge::Router(amount) => (amount, Fallback::FLASH.to_owned()),
            fallback::Charge::Local
                if usage.is_some_and(|u| u.input_tokens > 0 && u.output_tokens > 0) =>
            {
                (0, "ollama-local".to_owned())
            }
            fallback::Charge::Local => return Err("usage"),
        };
        let db = self.db.clone();
        let grant = self.grant.clone();
        let host = self.host.clone();
        let charged = crate::blocking::run(move || {
            let cost = Measured {
                microfuel: amount,
                basis: &basis,
            };
            let at = DaemonState::now_secs();
            db.charge_summary(&host, &grant, (generation, prev), cost, at)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
        if !charged {
            return Err("usage");
        }
        if amount > self.grant.max_microfuel {
            return Err("budget");
        }
        if let Some(summary) = attempt.turn_only {
            // Preserve the last verified revision just as for local excerpts.
            source(self, true).await?;
            let summary = turn_label(summary.outcome, &summary.text);
            return self.publish_local(record, generation, prev, summary).await;
        }
        let digest = attempt.digest.ok_or("unqualified")?;
        // This lookup also withdraws indexed prose if privacy was revoked during the call.
        source(self, true).await?;
        self.verify_context(&record, generation, prev).await?;
        let text = DigestText {
            short_turn: turn_label(digest.outcome, &digest.turn_summary),
            chapter: ChapterText {
                title: cleaned(&digest.chapter_title),
                summary: cleaned(&digest.chapter_summary),
            },
            finalized: match digest.finalized_chapter {
                // The helper was shown no previous chapter. A boundary can
                // close that entry, but it cannot supply unseen content.
                Some(_) if missing_chapter => Some(self.local_chapter(prev).await?),
                Some(previous) => Some(ChapterText {
                    title: cleaned(&previous.title),
                    summary: cleaned(&previous.summary),
                }),
                None => None,
            },
        };
        match self.publish(record, generation, prev, text).await? {
            DigestCommit::Applied { .. } => Ok(Publication::Chapter),
            DigestCommit::Cached => Ok(Publication::Cached),
            DigestCommit::Stale => Err("source"),
            DigestCommit::Withheld => Err("withheld"),
        }
    }

    async fn publish(
        &self,
        record: DigestSource,
        generation: u64,
        prev: u64,
        text: DigestText,
    ) -> Result<DigestCommit, &'static str> {
        let host = self.host.clone();
        let store = self.db.clone();
        let approval = self.approval.clone();
        if !automatic::current(self.state, &approval).await {
            return Err("withdrawn");
        }
        history_op(&self.history, move |db| {
            store
                .with_summary_approval(&approval, DaemonState::now_secs(), || {
                    db.try_commit_digest(&host, &record, generation, prev, text)
                })?
                .unwrap_or(Ok(DigestCommit::Withheld))
        })
        .await
    }

    // A paid call with no usable output must not strand all later turns.
    // Revalidate the source and entire prefix, preserve the last chapter and
    // label the short local extract explicitly. Never resend the failed input.
    async fn recover(&self) -> Result<(), &'static str> {
        if !automatic::current(self.state, &self.approval).await {
            return Err("withdrawn");
        }
        let meta = source(self, true).await?;
        let record = meta.record(None);
        let host = self.host.clone();
        let key = record.clone();
        let prep = history_op(&self.history, move |db| db.prepare_digest(&host, &key)).await?;
        let DigestState::Ready {
            generation,
            expected_previous_revision: prev,
            ..
        } = prep
        else {
            return Err("source");
        };
        let store = self.db.clone();
        let host = self.host.clone();
        let grant = self.grant.clone();
        if !matches!(
            crate::blocking::run(move || store.attempted_summary(&host, &grant, generation, prev))
                .await,
            Ok(Ok(true))
        ) {
            return Err("unqualified");
        }
        let selected = source(self, false).await?;
        let (_, answer, captions) = Self::selection(selected)?;
        let line = vapor_core::activity::shorten_message(
            if crate::trail::prefer_attachment_caption(
                &self.grant.session_id,
                &answer,
                !captions.is_empty(),
            ) {
                &captions
            } else {
                &answer
            },
        );
        let line = line
            .split_whitespace()
            .take(38)
            .collect::<Vec<_>>()
            .join(" ");
        let line = cleaned(&line);
        let short_turn = if line.trim().is_empty() {
            "Summary unavailable. Open the original reply.".to_string()
        } else {
            format!("Excerpt · {}", line.chars().take(480).collect::<String>())
        };
        self.publish_local(record, generation, prev, short_turn)
            .await
            .map(drop)
    }

    /// Status-only receipts never enter model selection or expense recovery.
    /// Verify the original revision and every predecessor before publishing.
    async fn terminal(&self, metadata: Value, label: &'static str) -> Result<(), &'static str> {
        let meta: Selected = serde_json::from_value(metadata).map_err(|_| "source")?;
        if meta.session_id != self.grant.session_id
            || meta.exchange_id != self.grant.exchange_id
            || meta.source_revision != self.grant.source_revision
            || meta.started_at_secs <= self.approval.job.policy.since
            || meta.started_at_secs > DaemonState::now_secs()
            || !automatic::current(self.state, &self.approval).await
        {
            return Err("withdrawn");
        }
        let record = meta.record(Some(label));
        let host = self.host.clone();
        let key = record.clone();
        match history_op(&self.history, move |db| db.prepare_digest(&host, &key)).await? {
            DigestState::Ready {
                generation,
                expected_previous_revision,
                ..
            } => self
                .publish_local(record, generation, expected_previous_revision, label.into())
                .await
                .map(drop),
            DigestState::Cached => Ok(()),
            DigestState::Withheld => Err("withheld"),
            DigestState::PendingPredecessor => Err("predecessor"),
        }
    }

    async fn local_chapter(&self, prev: u64) -> Result<ChapterText, &'static str> {
        let host = self.host.clone();
        let sid = self.grant.session_id.clone();
        let mut lane = history_op(&self.history, move |db| db.digest_lane(&host, &sid))
            .await?
            .ok_or("withheld")?;
        limit::retained_chapter(lane.pop(), prev)
    }

    async fn publish_local(
        &self,
        record: DigestSource,
        generation: u64,
        prev: u64,
        short_turn: String,
    ) -> Result<Publication, &'static str> {
        let chapter = self.local_chapter(prev).await?;
        self.verify_context(&record, generation, prev).await?;
        match self
            .publish(
                record,
                generation,
                prev,
                DigestText {
                    short_turn,
                    chapter,
                    finalized: None,
                },
            )
            .await?
        {
            DigestCommit::Cached => Ok(Publication::Cached),
            DigestCommit::Applied { .. } => Ok(Publication::Turn),
            _ => Err("withheld"),
        }
    }

    async fn prepare_reservation(
        &self,
        route: &ModelRoute,
        account: &AccountRecord,
        token: vapor_proto::LeaseToken,
        generation: u64,
        previous: u64,
        Headroom { meter, quote, .. }: Headroom,
    ) -> Result<Reservation, &'static str> {
        let db = self.db.clone();
        let m = route.model.clone();
        let approval = self.approval.clone();
        let grant = self.grant.clone();
        let effort = route.effort.clone();
        let identity = meter.identity.clone();
        // Probe the native seat after the terminal has answered. Open
        // the index here so that no file setup runs under the pool locks.
        let confirm = async {
            if !automatic::bound(self.state, &self.approval).await {
                return Err("withdrawn");
            }
            let history = history_op(&self.history, Ok).await?;
            let profile = Path::new(account.config_dir.as_deref().ok_or("capacity")?);
            let bin = route.program.to_str().ok_or("capacity")?;
            let signed_in = match account.provider {
                ProviderKind::Claude => crate::trail::claude_status(bin, profile)
                    .await
                    .and_then(|status| crate::trail::claude_identity(&status, profile)),
                _ => fallback::confirm(account, route).await,
            };
            if signed_in.as_ref() != Some(&identity) {
                return Err("capacity");
            }
            Ok(history)
        };
        self.state
            .prepare_automatic_summary(&account.id, token, meter, confirm, move |history, at| {
                db.reserve_summary(
                    (&approval, &grant),
                    (generation, previous),
                    (&m, &effort),
                    quote,
                    at,
                    |host, session| history.hold_summary_source(host, session),
                )
            })
            .await
    }

    fn subscription(
        &self,
        account: &AccountRecord,
        route: &ModelRoute,
        payer: String,
        input: &Input<'_>,
    ) -> impl FnOnce(BeforeInput<'_>) -> Result<Attempt, &'static str> + Send + 'static + use<>
    {
        let data = (
            input.turn,
            input.previous_chapter.to_owned(),
            input.current_chapter.to_owned(),
            input.request.to_owned(),
            input.response.to_owned(),
        );
        let acct = account.clone();
        let route = route.clone();
        let cap = self.grant.max_microfuel;
        move |permission| {
            vapor_providers::digest::run_authorized(
                &acct,
                &route,
                cap,
                &payer,
                &Input {
                    turn: data.0,
                    previous_chapter: &data.1,
                    current_chapter: &data.2,
                    request: &data.3,
                    response: &data.4,
                },
                permission,
            )
            .map_err(|_| "usage")
        }
    }
}

fn summary_failure(reason: &str) -> Option<SummaryResult> {
    match reason {
        "model" => Some(SummaryResult::Model),
        "capacity" => Some(SummaryResult::Capacity),
        "credits" => Some(SummaryResult::Credits),
        "agy-plan" => Some(SummaryResult::AgyPlan),
        "agy-profile" => Some(SummaryResult::AgyProfile),
        "agy-extensions" => Some(SummaryResult::AgyExtensions),
        "login" => Some(SummaryResult::Login),
        "price" => Some(SummaryResult::Price),
        "helium-price" => Some(SummaryResult::HeliumPrice),
        "meter" => Some(SummaryResult::Meter),
        automatic::QUOTE_UNAVAILABLE => Some(SummaryResult::EstimateMissing),
        automatic::QUOTE_EXCEEDED => Some(SummaryResult::EstimateLimit),
        "usage" | "unqualified" => Some(SummaryResult::Unavailable),
        _ => None,
    }
}

pub(crate) async fn generate(
    state: &DaemonState,
    db: &VaporStore,
    approval: Approval,
    grant: Request,
    metadata: Value,
    successor: Option<&str>,
) -> Result<SummaryObservation, &'static str> {
    let job = Job {
        state,
        db,
        approval,
        grant,
        path: crate::trail::executable().ok_or("source")?,
        history: history::path(&state.database_path().ok_or("source")?),
        host: state.host_id().0.clone(),
    };
    match automatic::outcome(&metadata).ok_or("source")? {
        automatic::Outcome::Local(label) => {
            job.terminal(metadata, label).await?;
            return Ok(SummaryObservation::LocalStatus);
        }
        automatic::Outcome::Completed => (),
    }
    let result = job.produce(successor).await;
    let observation = match result {
        Ok(Publication::Turn | Publication::Chapter) => Some(SummaryResult::Published),
        Ok(Publication::EstimateLimit) => Some(SummaryResult::EstimateLimit),
        Ok(Publication::Cached) => None,
        Err(reason) => summary_failure(reason),
    };
    if let Some(report) = observation {
        let work = job.approval.job.clone();
        let store = db.clone();
        let _ = crate::blocking::run(move || {
            store.note_summary(&work, report, DaemonState::now_secs())
        })
        .await;
    }
    match result {
        Ok(Publication::EstimateLimit) => Ok(SummaryObservation::LocalStatus),
        Err(reason @ ("unqualified" | "usage" | "duplicate" | "budget")) => {
            job.recover().await.map_err(|_| reason)?;
            Ok(SummaryObservation::ReplyFallback)
        }
        Ok(Publication::Chapter) => Ok(SummaryObservation::Summarized),
        Ok(Publication::Turn) => Ok(SummaryObservation::TurnOnly),
        Ok(Publication::Cached) => Ok(SummaryObservation::Cached),
        Err(reason) => Err(reason),
    }
}

// [sessions.chapters] A label shares the history limit with the turn.
#[test]
fn a_label_fits_even_when_the_summary_uses_every_character() {
    use vapor_proto::chapters::DigestOutcome::*;
    let full = "界".repeat(512);
    for (outcome, prefix) in [
        (Partial, "Work remains · "),
        (Asked, "Possible question · "),
        (Stuck, "Blocked · "),
        (Failed, "Failed · "),
    ] {
        let room = 512 - prefix.chars().count();
        let exact = "界".repeat(room);
        assert_eq!(turn_label(outcome, &exact), format!("{prefix}{exact}"));
        let line = turn_label(outcome, &full);
        assert_eq!(line.chars().count(), 512);
        assert_eq!(line, format!("{prefix}{}…", "界".repeat(room - 1)));
    }
    for outcome in [Done, Answered] {
        assert_eq!(turn_label(outcome, &full), full);
    }
}

// [sessions.chapters] Keep progress and dependencies visible even if the
// helper led with a successful part of the turn.
#[test]
fn summaries_distinguish_a_partial_success_and_a_wait_from_completion() {
    use vapor_proto::chapters::DigestOutcome::*;
    let text = "The build passed.";
    assert_eq!(
        turn_label(Partial, text),
        "Work remains · The build passed."
    );
    assert_eq!(turn_label(Stuck, text), "Blocked · The build passed.");
    assert_eq!(turn_label(Failed, text), "Failed · The build passed.");
    assert_eq!(
        turn_label(Asked, text),
        "Possible question · The build passed."
    );
    for outcome in [Done, Answered] {
        assert_eq!(turn_label(outcome, text), text);
    }
}

// [sessions.chapters] Keep the PR number without indexing the URL.
#[test]
fn inline_markdown_survives_summary_scrubbing() {
    use vapor_proto::chapters::DigestOutcome::Partial;
    let text = "**Merged** PR #42. Run `cargo test` next.";
    assert_eq!(turn_label(Partial, text), format!("Work remains · {text}"));
    let chapter = cleaned(&format!("{text} https://example.org/repo/pull/42"));
    assert_eq!(chapter, format!("{text} [url]"));
}

#[test]
fn a_codex_rendering_placeholder_never_leads_the_pending_turn() {
    let placeholder = "Unable to render here.";
    let labels = "diagram: Reset flow\nimage: New panel";
    let preview =
        |sid, answer: &str, labels: &str| local_preview(sid, answer.into(), labels.into());
    assert_eq!(
        preview("codex:fixture", placeholder, labels),
        format!("{labels}\n{placeholder}")
    );
    assert_eq!(preview("codex:fixture", placeholder, ""), placeholder);
    assert_eq!(preview("codex:fixture", "", labels), labels);
    let prose = "Unable to render here. Open the guide.";
    for (sid, answer) in [("codex:fixture", prose), ("claude:fixture", placeholder)] {
        assert_eq!(preview(sid, answer, labels), format!("{answer}\n{labels}"));
    }
}

#[test]
fn a_summary_loses_a_secret_before_a_long_text_is_cut() {
    assert_eq!(cleaned("Set DB_PASS=hunter2."), "Set DB_PASS=[redacted].");
    // The filter for personal details reads 64 KiB, which end within this key.
    let text = format!("{}Kf8sQz2LmX9vTb4R", "word ".repeat(13_105));
    assert!(!cleaned(&text).contains("Kf8"));
}

#[test]
fn the_summary_reads_the_mission_request_and_the_follow_up() {
    let chat = "You are the chat of a Vapor mission. The person talks to you here. \
                Vapor starts workers.\n\nThe newest entries of the log:\n\n- w1: Ready.\n\n\
                The brief:\n\nCheck the parser.";
    let worker = "You are w1, a worker of the Vapor mission \"Parser\". Do the work below \
                  and nothing else. You work in /work/app.\n\nYour work:\n\nAdd tests.";
    for (opening, request) in [(chat, "Check the parser."), (worker, "Add tests.")] {
        let segments: Vec<Segment> = serde_json::from_value(json!([
            {"prompt": "Continue."},
            {"prompt": opening, "final_reply": "Started."},
            {"final_reply": "Ready."},
            {"prompt": "Show the results."}
        ]))
        .unwrap();
        assert_eq!(
            summary_request(&segments),
            format!("Continue.\n{request}\nShow the results.")
        );
    }
}

#[test]
fn long_replies_preserve_the_ask_and_captions() {
    let label = Attachment {
        id: "a".repeat(64),
        kind: "diagram".into(),
        label: "Latest topology".into(),
    }
    .caption()
    .unwrap();
    let (q, a) = model_text(
        &"🍙".repeat(5300),
        &format!("Start {} Which plan?", "🌀".repeat(10240)),
        &label,
        5_000_000,
    );
    assert!(q.len() + a.len() <= 32768);
    assert!(
        a.starts_with("Start ")
            && a.ends_with("Which plan?\n[Attached diagram: Latest topology]")
            && a.contains("middle omitted")
    );
    assert!(q.contains("middle omitted"));
    assert_eq!(
        model_text("Q", "A", "", 2_000_000),
        ("Q".into(), "A".into())
    );
}

#[test]
fn every_attachment_reaches_the_helper_even_between_two_long_captions() {
    let labels = (1..=32)
        .map(|n| {
            Attachment {
                id: "a".repeat(64),
                kind: "image".into(),
                label: format!("S{n:02} {}", "🌀".repeat(95)),
            }
            .caption()
            .unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n");
    for (fuel, limit) in [(1_000_000, 2048), (2_000_000, 8192), (5_000_000, 32768)] {
        for reply in [
            "".into(),
            format!("Start {} Ready to approve?", "🌀".repeat(10240)),
        ] {
            let (prompt, answer) = model_text("Review", &reply, &labels, fuel);
            assert!(prompt.len() + answer.len() <= limit);
            assert_eq!(prompt, "Review");
            if !reply.is_empty() {
                assert!(answer.starts_with("Start ") && answer.contains("Ready to approve?"));
            }
            let mut remaining = answer.as_str();
            for n in 1..=32 {
                remaining = remaining
                    .split_once(&format!("image: S{n:02}"))
                    .expect("missing caption")
                    .1;
            }
        }
    }
}

#[cfg(test)]
fn account(readiness: AccountReadiness) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: vapor_proto::AccountId("claude:fixture".into()),
        provider: ProviderKind::Claude,
        label: "Fixture".into(),
        readiness,
        usage: None,
        host_id: None,
        pinned_host: None,
        config_dir: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: false,
    }
}

#[test]
fn only_a_login_or_quota_gap_defers_admission() {
    let held = account(vapor_core::ranking::hold_readiness("Paused".into(), None));
    let timed = account(vapor_core::ranking::hold_readiness(
        "Paused".into(),
        Some(20),
    ));
    let limited = account(AccountReadiness::Limited {
        resets_at_secs: Some(20),
        reason: "Limit".into(),
    });
    let signed_out = account(AccountReadiness::SignedOut);
    let host = vapor_proto::HostId("fixture".into());
    let waits = |accounts: &[AccountRecord]| waiting_for_claude(accounts, &host, 10);
    let mut remote = account(AccountReadiness::Ready);
    remote.host_id = Some(vapor_proto::HostId("remote-fixture".into()));
    assert!(waits(&[remote, signed_out.clone()]));
    assert!(waits(&[]));
    assert!(waits(std::slice::from_ref(&limited)));
    assert!(waits(std::slice::from_ref(&signed_out)));
    assert!(!waits(std::slice::from_ref(&held)));
    assert!(!waits(std::slice::from_ref(&timed)));
    assert!(!waits(&[held.clone(), timed.clone()]));
    assert!(waits(&[held, signed_out.clone()]));
    assert!(waits(&[timed, signed_out.clone()]));
    assert!(!waits(&[
        signed_out,
        limited,
        account(AccountReadiness::Ready)
    ]));
}

// [missions.reserve]
#[tokio::test]
async fn a_mission_resuming_before_reservation_keeps_the_last_tenth() {
    use vapor_proto::{BasisPoints, ModelTier, QuotaWindow, UsageSnapshot};

    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let now = DaemonState::now_secs();
    let mut login = account(AccountReadiness::Ready);
    login.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(QuotaWindow {
            used: BasisPoints::NINETY_PERCENT,
            resets_at_secs: Some(now + 86_400),
            window_secs: 604_800,
        }),
        ..Default::default()
    });
    let meter = state.summary_meter_for_test(&login).await;
    let lease = state
        .acquire_lease(AcquireLeaseRequest {
            session_id: SessionId("summary".into()),
            host_id: state.host_id().clone(),
            provider: login.provider,
            tier: ModelTier::Standard,
            exclude_accounts: Vec::new(),
            allow_model_fallback: false,
            allow_cross_provider: false,
            has_queued_images: false,
            ttl_secs: 120,
        })
        .await
        .unwrap()
        .unwrap();
    let prepare = |may_spend: bool| {
        let ledger = state.ledger().clone();
        state.prepare_automatic_summary(
            &login.id,
            lease.token,
            meter.clone(),
            std::future::ready(Ok(())),
            move |(), _| {
                assert!(may_spend, "spent the managers' reserve");
                assert!(ledger.try_write().is_err());
                Ok(())
            },
        )
    };

    // The helper is ready. Only its final request for input remains.
    let commit = prepare(false).await.unwrap();
    state.connections_only_for_test(true);
    assert_eq!(commit(), Err("capacity"));
    state.connections_only_for_test(false);

    let commit = prepare(false).await.unwrap();
    state.mission_memory().note(true, 0);
    assert_eq!(commit(), Err("capacity"));

    let commit = prepare(true).await.unwrap();
    state.mission_memory().note(false, 0);
    assert_eq!(commit(), Ok(()));

    // The same meter and lease are usable once another login holds the reserve.
    state.mission_memory().note(true, 0);
    let commit = prepare(true).await.unwrap();
    let mut other = login.clone();
    other.id.0 = "claude:other".into();
    state.ledger().write().await.upsert_account(other);
    assert_eq!(commit(), Ok(()));
}

#[tokio::test]
async fn admission_rechecks_login_after_reading_the_turn() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let db = state.vapor_store().unwrap();
    let grant = vapor_store::summaries::digest::request(&json!({
        "session_id": format!("claude:{}", "a".repeat(24)),
        "exchange_id": format!("e_{}", "b".repeat(24)),
        "source_revision": "c".repeat(64),
        "vendors": ["claude"],
        "retain": "local_summaries",
        "context": "session_chapter_summaries",
        "max_microfuel": 1_000_000,
    }))
    .unwrap();
    let choice = Choice::default();
    let fixture = || SessionId("fixture".into());
    let admit = || qualified(&state, &db, &grant, fixture(), None, &choice);
    let until = Some(DaemonState::now_secs() + 3600);
    for (after_read, expected) in [
        (AccountReadiness::SignedOut, "login"),
        (
            AccountReadiness::Limited {
                resets_at_secs: until,
                reason: "Limit".into(),
            },
            "login",
        ),
        (
            vapor_core::ranking::hold_readiness("Paused".into(), None),
            "unqualified",
        ),
        (
            vapor_core::ranking::hold_readiness("Paused".into(), until),
            "unqualified",
        ),
    ] {
        state
            .upsert_account(account(AccountReadiness::Ready))
            .await
            .unwrap();
        assert!(!waiting_for_claude(
            &state.accounts().await,
            state.host_id(),
            DaemonState::now_secs()
        ));
        state.upsert_account(account(after_read)).await.unwrap();
        assert_eq!(admit().await.err(), Some(expected));
    }
}

#[tokio::test]
async fn local_status_members_fit_the_metadata_pipe_without_widening_selection() {
    use automatic::METADATA_BYTES;
    use vapor_proto::chapters::INTERRUPTED_TURN;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("status.json");
    let read = || {
        let mut cmd = tokio::process::Command::new("/bin/cat");
        cmd.arg(&file);
        revisions::pipe(cmd, None, METADATA_BYTES)
    };
    // A noninitial turn has a full predecessor ID. Use the longest terminal
    // status and full-width IDs even when the turn contains 2,048 members.
    for count in [2048, 2049] {
        let ids = (0..count)
            .map(|i| format!("e_{i:024x}"))
            .collect::<Vec<_>>();
        let report = json!({"action":"terminal","status":"Interrupted",
            "session_id":format!("codex:{:024x}",1),"exchange_id":ids[0],
            "source_revision":"f".repeat(64),"turn":8192,
            "previous_exchange_id":format!("e_{:024x}",9000),
            "started_at_secs":253402300799u64, "member_exchange_ids":ids});
        let bytes = format!("{report}\n");
        std::fs::write(&file, &bytes).unwrap();
        let reply = read().await.unwrap();
        assert_eq!(reply, bytes.as_bytes());
        let meta: Value = serde_json::from_slice(&reply).unwrap();
        let Some(automatic::Outcome::Local(label)) = automatic::outcome(&meta) else {
            panic!("expected a local status")
        };
        assert_eq!(label, INTERRUPTED_TURN);
        let selected: Selected = serde_json::from_value(meta).unwrap();
        let db = SearchIndex::open_in_memory().unwrap();
        assert!(db.prepare_digest("host", &selected.record(None)).is_err());
        let prepared = db.prepare_digest("host", &selected.record(Some(label)));
        if count == 2048 {
            assert!(matches!(prepared, Ok(DigestState::PendingPredecessor)));
        } else {
            assert!(prepared.is_err());
        }
    }
    std::fs::write(&file, vec![b'x'; METADATA_BYTES as usize + 1]).unwrap();
    assert!(read().await.is_none());
}

// [sessions.chapters]
/// What the database and the index do for one summary: a finished turn is queued, paid for,
/// and given a chapter.
#[tokio::test]
async fn a_finished_turn_gets_a_chapter_with_a_summary() {
    use vapor_events::{Append, Class, EventType, Subject, Timestamp, Trust};
    use vapor_store::summaries::automatic::{Progress, Settings};
    const HOST: &str = "local-host";
    const SESSION: &str = "claude:0123456789abcdef01234567";
    const EXCHANGE: &str = "e_0123456789abcdef01234567";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vapor.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    db.set_auto_summary(HOST, "claude", 20, 2, 10).unwrap();
    db.upsert_task(
        &serde_json::from_value(json!({
            "id": "task", "prompt": "review", "title": "review", "provider": "claude",
            "cwd": "/fixture", "project": "fixture", "rex_session": "s",
            "session_id": "wrapper", "host_id": HOST, "state": "idle", "headline": "",
            "created_at_secs": 11, "updated_at_secs": 12
        }))
        .unwrap(),
    )
    .unwrap();
    db.append_event(&Append {
        id: None,
        source: "test".into(),
        event_type: EventType::parse("session.updated").unwrap(),
        class: Class::State,
        time: Timestamp::from_secs(12),
        received: Timestamp::from_secs(12),
        host: HOST.into(),
        subject: Subject::parse("session/task").unwrap(),
        refs: Default::default(),
        cause: None,
        depth: 0,
        trust: Trust::Internal,
        data: json!({}),
    })
    .unwrap();

    let job = db.next_summary(HOST, 13).unwrap().expect("a queued turn");
    let approval = Approval {
        binding: db.task_chapter_binding(HOST, "task").unwrap().unwrap(),
        session: SESSION.into(),
        job,
    };
    let grant = vapor_store::summaries::digest::request(&json!({
        "session_id": SESSION, "exchange_id": EXCHANGE, "source_revision": "a".repeat(64),
        "context": "session_chapter_summaries", "retain": "local_summaries",
        "vendors": ["claude"], "max_microfuel": 2_000_000
    }))
    .unwrap();
    let source = history::DigestSource {
        session_id: SESSION.into(),
        exchange_id: EXCHANGE.into(),
        source_revision: "a".repeat(64),
        previous_exchange_id: None,
        member_exchange_ids: vec![EXCHANGE.into()],
        local_status: None,
        started_at_secs: 11,
        turn: 1,
        project: None,
    };
    let index = SearchIndex::open_history(&history::path(&path), true).unwrap();
    let history::DigestState::Ready {
        generation,
        expected_previous_revision,
        ..
    } = index.prepare_digest(HOST, &source).unwrap()
    else {
        panic!("the first turn has nothing to wait for");
    };
    let lineage = (generation, expected_previous_revision);
    let quote = db.summary_capacity(HOST, 13).unwrap();
    let reserved = db
        .reserve_summary(
            (&approval, &grant),
            lineage,
            ("claude-sonnet-5-6", "low"),
            quote,
            14,
            |_, _| Ok(Some(())),
        )
        .unwrap();
    assert!(matches!(reserved, Reserved::Granted));
    // Trail knows the previous Sonnet. The reservation still names the model we ran.
    let bin = dir.path().join("trail");
    vapor_test_support::write_executable(
        &bin,
        r#"#!/bin/sh
set -eu
case "$1" in
    forecast)
        test "$7" = claude-sonnet-5-5
        echo '{"account":"login","has_reference_price":true}' ;;
    price-references)
        test "$2 $3" = "--provider anthropic"
        echo '["claude-sonnet-5-5"]' ;;
    helper-receipt)
        case "$(cat)" in
            *'"model":"claude-sonnet-5-6"'*) echo '{"microfuel":null,"reason":"unpriced_call"}' ;;
            *'"model":"claude-sonnet-5-5"'*) echo '{"microfuel":123456,"basis":"fixture"}' ;;
            *) exit 1 ;;
        esac ;;
    *) exit 1 ;;
esac
"#,
        0o700,
    );
    let (reference, _) = pricing::forecast(
        &bin,
        "login",
        4.0,
        ProviderKind::Claude,
        "claude-sonnet-5-6",
    )
    .await
    .unwrap();
    let usage = vapor_providers::digest::Usage {
        input_tokens: 123,
        output_tokens: 45,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_creation: None,
    };
    let (microfuel, basis) = reference.price(&bin, &usage).await.unwrap();
    let cost = Measured {
        microfuel,
        basis: &basis,
    };
    assert!(db.charge_summary(HOST, &grant, lineage, cost, 15).unwrap());
    let status = db.auto_summary_status(HOST, 15).unwrap();
    assert_eq!(status.daily_microfuel, 20_000_000);
    assert_eq!(status.used_microfuel, 123_456);
    let commit = db
        .with_summary_approval(&approval, 16, || {
            let text = history::DigestText {
                short_turn: "Fixed the failing login test".into(),
                chapter: history::ChapterText {
                    title: "Login repair".into(),
                    summary: "The login test passes again.".into(),
                },
                finalized: None,
            };
            index.try_commit_digest(HOST, &source, lineage.0, lineage.1, text)
        })
        .unwrap()
        .expect("the person's permission still holds")
        .unwrap();
    assert!(matches!(commit, history::DigestCommit::Applied { .. }));

    let lane = index.digest_lane(HOST, SESSION).unwrap().unwrap();
    assert_eq!(lane[0].chapter_title.as_deref(), Some("Login repair"));
    db.note_summary(&approval.job, SummaryResult::Published, 16)
        .unwrap();
    db.finish_summary(&approval.job, Progress::CaughtUp, 16)
        .unwrap();

    // The person adds readers while the session is still open. Its first
    // turn must still pass the worker's start-time check and stay cached.
    let expanded = db
        .configure_summary_destinations(
            HOST,
            Settings {
                source: "all",
                daily: 20,
                turn: 2,
                choice: Choice::default(),
                expected_revision: Some(status.revision()),
            },
            Some(&Fallback::SESSION_WRITERS),
            17,
        )
        .unwrap();
    assert_eq!(expanded.revision(), status.revision() + 1);
    assert_eq!(expanded.last_generated_at_secs, 16);
    assert!(
        db.with_summary_approval(&approval, 17, || ())
            .unwrap()
            .is_none()
    );
    assert!(db.next_summary(HOST, 17).unwrap().is_none());
    let job = db
        .next_summary(HOST, 18)
        .unwrap()
        .expect("the queued session");
    assert!(source.started_at_secs > job.policy.since);
    assert!(matches!(
        index.prepare_digest(HOST, &source).unwrap(),
        DigestState::Cached
    ));

    // The next turn is handed the stored summary of this chapter.
    let next = history::DigestSource {
        exchange_id: "e_111111111111111111111111".into(),
        member_exchange_ids: vec!["e_111111111111111111111111".into()],
        previous_exchange_id: Some(EXCHANGE.into()),
        turn: 2,
        started_at_secs: 18,
        ..source
    };
    let history::DigestState::Ready {
        current_chapter_summary,
        generation,
        expected_previous_revision,
        ..
    } = index.prepare_digest(HOST, &next).unwrap()
    else {
        panic!("the second turn follows the first");
    };
    assert!(
        current_chapter_summary
            .unwrap()
            .contains("The login test passes again.")
    );
    let approval = Approval { job, ..approval };
    let mut grant = grant;
    grant.vendors = approval.job.policy.vendors();
    grant.exchange_id.clone_from(&next.exchange_id);
    let reserved = db
        .reserve_summary(
            (&approval, &grant),
            (generation, expected_previous_revision),
            ("gpt-6.1-terra", "low"),
            db.summary_capacity(HOST, 18).unwrap(),
            18,
            |_, _| Ok(Some(())),
        )
        .unwrap();
    assert!(matches!(reserved, Reserved::Granted));
    let text = DigestText {
        short_turn: "Added a regression test".into(),
        chapter: ChapterText {
            title: "Login repair".into(),
            summary: "The login fix now has a regression test.".into(),
        },
        finalized: None,
    };
    let commit = db
        .with_summary_approval(&approval, 19, || {
            index.try_commit_digest(HOST, &next, generation, expected_previous_revision, text)
        })
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(commit, DigestCommit::Applied { .. }));
    assert_eq!(index.digest_lane(HOST, SESSION).unwrap().unwrap().len(), 2);
}
