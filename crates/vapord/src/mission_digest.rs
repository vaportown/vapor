// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Produce one scrubbed turn digest and chapter update under a scoped person grant.

use crate::{
    state::DaemonState,
    trail::revisions::{self, SourceRevision},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use vapor_core::mission_routing::{MissionRoutingPreferences, ModelFamily};
use vapor_proto::{
    AccountRecord, AcquireLeaseRequest, Lease, ModelTier, ProviderKind, SessionId,
    missions::WorkClass,
};
use vapor_providers::{
    digest::{Attempt, Input},
    mission_routing::{self, ModelRoute},
};
use vapor_search::{
    SearchIndex,
    history::{self, ChapterText, DigestCommit, DigestSource, DigestState, DigestText},
};
use vapor_store::{
    VaporStore,
    mission_effects::{
        MissionEffect,
        digest::{self, CapacityQuote, Measured, Published, Request, Reserved},
    },
};

#[derive(Deserialize)]
struct Segment {
    prompt: Option<String>,
    final_reply: Option<String>,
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
    fn record(&self) -> DigestSource {
        DigestSource {
            session_id: self.session_id.clone(),
            exchange_id: self.exchange_id.clone(),
            source_revision: self.source_revision.clone(),
            previous_exchange_id: self.previous_exchange_id.clone(),
            member_exchange_ids: self.member_exchange_ids.clone(),
            started_at_secs: self.started_at_secs,
            turn: u64::from(self.turn),
            project: None,
        }
    }
}

async fn trail(path: &Path, command: &str, body: &Value) -> Option<Value> {
    let data = serde_json::to_vec(body).ok()?;
    let mut cmd = tokio::process::Command::new(path);
    cmd.arg(command);
    serde_json::from_slice(&revisions::pipe(cmd, Some(&data), 256 * 1024).await?).ok()
}

async fn history_op<T: Send + 'static>(
    path: &Path,
    work: impl FnOnce(SearchIndex) -> Result<T, vapor_search::SearchError> + Send + 'static,
) -> Result<T, &'static str> {
    let path = path.to_owned();
    crate::blocking::run(move || work(SearchIndex::open_history(&path, true)?))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("withheld")
}

async fn source(
    path: &Path,
    history: &Path,
    host: &str,
    grant: &Request,
    metadata_only: bool,
) -> Result<Selected, &'static str> {
    let selection = json!({
        "session_id": grant.session_id,
        "exchange_id": grant.exchange_id,
        "metadata_only": metadata_only,
    });
    let v = trail(path, "summary-input", &selection)
        .await
        .ok_or("source")?;
    let withdrawn = if v["action"] == "unavailable" && v["reason"] == "unknown_or_noncanonical_turn"
    {
        // Only a complete native reread can prove that this opaque ID disappeared.
        let refs = json!({"session_id":grant.session_id,"exchange_ids":[grant.exchange_id]});
        let report = trail(path, "history-documents", &refs)
            .await
            .ok_or("source")?;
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
        let host = host.to_owned();
        let batch = history::Batch {
            session_id: grant.session_id.clone(),
            project: None,
            changes: vec![history::Change::Suppress {
                exchange_id: grant.exchange_id.clone(),
            }],
        };
        history_op(history, move |db| db.history_apply(&host, batch)).await?;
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
        let record = ready.record();
        let host = host.to_owned();
        history_op(history, move |db| db.prepare_digest(&host, &record)).await?;
        return Err("source");
    }
    Ok(ready)
}

async fn cleaned(state: &DaemonState, text: &str) -> Result<String, &'static str> {
    state
        .checked_name_text(history::scrub(text))
        .await
        .map_err(|_| "withheld")
}

async fn qualified(
    state: &DaemonState,
    db: &VaporStore,
    grant: &Request,
    effect: &MissionEffect,
) -> Result<(ModelRoute, AccountRecord, Lease, CapacityQuote), &'static str> {
    if !grant.vendors.contains(&ProviderKind::Claude) {
        return Err("unqualified");
    }
    let accounts = state.accounts().await;
    let candidates: Vec<_> = accounts
        .iter()
        .filter(|a| a.provider == ProviderKind::Claude)
        .cloned()
        .collect();
    let home = state.effective_home_dir();
    let routes = crate::blocking::run(move || {
        let prefs = MissionRoutingPreferences::fixed_order(vec![ModelFamily::Sonnet]);
        mission_routing::resolve_for_admission(
            &home,
            &home,
            WorkClass::Routine,
            &candidates,
            &prefs,
        )
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or("unqualified")?;
    if routes.is_empty() {
        return Err("unqualified");
    }
    for route in routes {
        let Some(account) = accounts
            .iter()
            .find(|a| a.id == route.account_id && route.matches_account(a))
        else {
            continue;
        };
        if headroom(state, db, account, &route.model, grant.max_microfuel, None)
            .await
            .is_none()
        {
            continue;
        }
        let req = AcquireLeaseRequest {
            session_id: SessionId(format!("system-digest-{}-{}", effect.mission, effect.key)),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Hydrogen,
            exclude_accounts: accounts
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
        if lease.account_id == account.id
            && let Some(quote) = headroom(
                state,
                db,
                account,
                &route.model,
                grant.max_microfuel,
                Some(lease.token),
            )
            .await
        {
            return Ok((route, account.clone(), lease, quote));
        }
        let _ = state.release_lease(lease.token).await;
    }
    Err("capacity")
}

// spec[impl helper.headroom]
async fn headroom(
    state: &DaemonState,
    db: &VaporStore,
    account: &AccountRecord,
    model: &str,
    max: u64,
    token: Option<vapor_proto::LeaseToken>,
) -> Option<CapacityQuote> {
    let (key, observed) = state.mission_capacity_binding(&account.id, token).await?;
    let path = crate::trail::executable()?;
    let model = mission_routing::forecast_model(account.provider, model)?;
    let db = db.clone();
    let quote = crate::blocking::run(move || db.digest_capacity(observed))
        .await
        .ok()?
        .ok()?;
    // Leave at least the same allowance for interactive work after this call.
    let fit = crate::trail::forecast(
        &path,
        &key,
        Some((2 * max + quote.charged_since) as f64 / 1_000_000.0),
        Some(model),
    )
    .await?;
    let buckets = fit["buckets"].as_array()?;
    let applicable: Vec<_> = buckets
        .iter()
        .filter(|b| b["historical_plan"] != true && b["model_scope"] != "inapplicable")
        .collect();
    let fits = !applicable.is_empty()
        && fit["has_reference_price"] == true
        && fit["fit"] == "yes"
        && fit["conflicting_observations"] == 0
        && applicable.iter().all(|b| {
            b["fit"] == "yes"
                && b["stale"] == false
                && b["observed_at"].as_u64() == Some(observed)
                && b["resets_at"]
                    .as_u64()
                    .is_some_and(|n| n > DaemonState::now_secs())
        })
        && state.mission_capacity_binding(&account.id, token).await == Some((key, observed));
    fits.then_some(quote)
}

struct Job<'a> {
    state: &'a DaemonState,
    db: &'a VaporStore,
    effect: &'a MissionEffect,
    grant: Request,
    path: PathBuf,
    history: PathBuf,
    host: String,
}

impl Job<'_> {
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

    async fn produce(&self, receipt: &mut Option<Published>) -> Result<(), &'static str> {
        let meta = source(&self.path, &self.history, &self.host, &self.grant, true).await?;
        let record = meta.record();
        let host = self.host.clone();
        let key = record.clone();
        let prep = history_op(&self.history, move |db| db.prepare_digest(&host, &key)).await?;
        let (generation, prev, current, old) = match prep {
            DigestState::Cached => return Ok(()),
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
        let selected = source(&self.path, &self.history, &self.host, &self.grant, false).await?;
        let (mut prompts, mut answers) = (Vec::new(), Vec::new());
        for segment in selected.segments {
            if let Some(s) = segment.prompt {
                prompts.push(s)
            }
            if let Some(s) = segment.final_reply {
                answers.push(s)
            }
        }
        let prompt = cleaned(self.state, &prompts.join("\n")).await?;
        let answer = cleaned(self.state, &answers.join("\n")).await?;
        let current = cleaned(self.state, &current).await?;
        let old = cleaned(self.state, &old).await?;
        let (route, account, lease, quote) =
            qualified(self.state, self.db, &self.grant, self.effect).await?;
        let input = Input {
            turn: meta.turn,
            previous_chapter: &old,
            current_chapter: &current,
            request: &prompt,
            response: &answer,
        };
        let observations = self.state.begin_observation().await;
        let result = match self.verify_context(&record, generation, prev).await {
            Ok(()) => {
                self.state
                    .chapter_reads()
                    .call_digest(
                        &record,
                        prev,
                        (&prompt, &answer),
                        self.reserve(&route, generation, prev, quote),
                        || self.infer(&account, &route, &input),
                    )
                    .await
            }
            Err(reason) => Err(reason),
        };
        let _ = self.state.release_lease(lease.token).await;
        let mut attempt = result?;
        let usage = attempt.usage.take().ok_or("usage")?;
        let quote=trail(&self.path,"helper-receipt",&json!({"provider":"anthropic","model":route.model,"input":usage.input_tokens,
            "output":usage.output_tokens,"cache_read":usage.cache_read_input_tokens,"cache_write":usage.cache_creation_input_tokens,
            "cache_write_1h":usage.cache_creation.map(|c|c.ephemeral_1h_input_tokens)})).await.ok_or("usage")?;
        let amount = quote["microfuel"].as_u64().ok_or("usage")?;
        let basis = quote["basis"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or("usage")?;
        let db = self.db.clone();
        let effect = self.effect.clone();
        let basis = basis.to_owned();
        let measurements = observations.map(|permit| (permit, self.grant.session_id.clone()));
        let charged = crate::blocking::run(move || {
            let charged = db.charge_digest(
                &effect,
                Measured {
                    microfuel: amount,
                    basis: &basis,
                },
                DaemonState::now_secs(),
            )?;
            if charged && let Some((permit, session)) = measurements {
                use vapor_store::local_health::{Purpose, Sample, Scope};
                let scope = Scope {
                    session: Some(&session),
                    mission: Some(&effect.mission),
                    harness: Some(&account.id.0),
                    model: Some(&route.model),
                    client: None,
                };
                let operation = format!("digest/{}/{}", effect.mission, effect.key);
                permit.record(
                    scope,
                    Sample::Fuel {
                        purpose: Purpose::System,
                        microfuel: amount,
                    },
                    Some(&operation),
                );
                if let Some(api_ms) = attempt.api_ms {
                    permit.record(
                        scope,
                        Sample::ClientTurn {
                            codex_review: false,
                            first_token_at_ms: None,
                            api_ms: Some(api_ms),
                            output_tokens: Some(usage.output_tokens),
                            first_token_ms: None,
                        },
                        Some(&operation),
                    );
                }
            }
            Ok::<_, String>(charged)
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
        let digest = attempt.digest.ok_or("unqualified")?;
        // This lookup also withdraws indexed prose if privacy was revoked during the call.
        source(&self.path, &self.history, &self.host, &self.grant, true).await?;
        self.verify_context(&record, generation, prev).await?;
        let text = DigestText {
            short_turn: cleaned(self.state, &digest.turn_summary).await?,
            chapter: ChapterText {
                title: cleaned(self.state, &digest.chapter_title).await?,
                summary: cleaned(self.state, &digest.chapter_summary).await?,
            },
            finalized: match digest.finalized_chapter {
                Some(previous) => Some(ChapterText {
                    title: cleaned(self.state, &previous.title).await?,
                    summary: cleaned(self.state, &previous.summary).await?,
                }),
                None => None,
            },
        };
        let host = self.host.clone();
        match history_op(&self.history, move |db| {
            db.commit_digest(&host, &record, generation, prev, text)
        })
        .await?
        {
            DigestCommit::Applied { revision } => {
                *receipt = Some(Published {
                    revision,
                    starts_chapter: digest.starts_chapter,
                    outcome: digest.outcome,
                    outstanding_questions: u8::try_from(digest.asks.len())
                        .map_err(|_| "unqualified")?,
                });
                Ok(())
            }
            DigestCommit::Cached => Ok(()),
            DigestCommit::Stale => Err("source"),
            DigestCommit::Withheld => Err("withheld"),
        }
    }

    async fn reserve(
        &self,
        route: &ModelRoute,
        generation: u64,
        previous: u64,
        quote: CapacityQuote,
    ) -> Result<Reserved, &'static str> {
        let db = self.db.clone();
        let effect = self.effect.clone();
        let m = route.model.clone();
        crate::blocking::run(move || {
            db.reserve_digest(
                &effect,
                generation,
                previous,
                &m,
                quote,
                DaemonState::now_secs(),
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("budget")
    }

    async fn infer(
        &self,
        account: &AccountRecord,
        route: &ModelRoute,
        input: &Input<'_>,
    ) -> Result<Attempt, &'static str> {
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
        crate::blocking::run(move || {
            vapor_providers::digest::run(
                &acct,
                &route,
                cap,
                &Input {
                    turn: data.0,
                    previous_chapter: &data.1,
                    current_chapter: &data.2,
                    request: &data.3,
                    response: &data.4,
                },
            )
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("usage")
    }
}

pub(super) async fn run(
    state: DaemonState,
    db: VaporStore,
    effect: MissionEffect,
) -> Result<bool, String> {
    let mut receipt = None;
    let result = if let (Some(grant), Some(path), Some(history_path)) = (
        digest::request(&effect.args),
        crate::trail::executable(),
        state.database_path(),
    ) {
        let job = Job {
            state: &state,
            db: &db,
            effect: &effect,
            grant,
            path,
            history: history::path(&history_path),
            host: state.host_id().0.clone(),
        };
        job.produce(&mut receipt).await
    } else {
        Err("unqualified")
    };
    crate::blocking::run(move || {
        db.finish_digest(&effect, receipt, result.err(), DaemonState::now_secs())
    })
    .await
    .map_err(|e| e.to_string())?
}
