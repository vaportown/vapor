// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Daemon-side coordination for host-exclusive login slots (such as Antigravity),
//! pool-wide fuel horizon governance, and per-harness health telemetry.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use vapor_core::PoolLedger;
use vapor_core::exclusive_slot::{SlotSwitchPlan, plan_slot_switch};
use vapor_core::fuel_governor::{
    FuelGovernorConfig, ScheduledMissionDemand, evaluate_pool_horizon,
};
use vapor_core::health::{LONG_HEALTH_WINDOW_SECS, summarize_harness_health};
use vapor_core::ranking::operator_hold;
use vapor_events::Trust;
use vapor_notify::{
    AnswerPath, Content, How, Kind, Need, Origin, Reason, Refs, Request, RequestAction, Urgency,
};
use vapor_proto::missions::{MissionStatus, MissionWake};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, DrainStrategy, EXCLUSIVE_SLOT_FACET,
    ExclusiveSlotMeta, ExclusiveSlotState, HarnessHealthEvent, HarnessHealthEventKind,
    HarnessHealthSummary, HealthComparisonReport, PoolEvent, PoolFuelHorizon, ProviderConcurrency,
    ProviderKind, RecordHealthSignalRequest, SwitchSlotResponse,
};
use vapor_providers::agy_login::{
    AgySlotAuthDriver, SlotAuthDriver, SlotSwitchTarget, SwitchFailure,
};
use vapor_providers::browser::{BrowserTransport, HttpBrowserClient};
use vapor_providers::claude_reset::{resolve_browser_token, resolve_browser_url};
use vapor_store::notifications::{Step, Write, fresh_id};

use crate::state::DaemonState;

/// Key prefix for exclusive-slot sign-in notifications.
pub(crate) const KEY_PREFIX: &str = "agy-slot-switch:";
/// Cooldown before retrying an automatic slot switch for a harness that failed.
const AUTO_SWITCH_RETRY_SECS: u64 = 15 * 60;

/// In-memory coordination state for host-exclusive login slot switches.
pub(crate) struct SlotSwitchNotes {
    switching: StdMutex<BTreeSet<ProviderKind>>,
    failed: StdMutex<BTreeMap<AccountId, (u64, String)>>,
    auto: AtomicBool,
}

impl Default for SlotSwitchNotes {
    fn default() -> Self {
        let auto = !cfg!(test)
            && crate::auto_claim::enabled(std::env::var("VAPOR_AUTO_SWITCH_SLOT").ok().as_deref());
        Self {
            switching: StdMutex::default(),
            failed: StdMutex::default(),
            auto: AtomicBool::new(auto),
        }
    }
}

fn lock<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct AccountChange<'a> {
    writes: &'a crate::blocking::HealthWrites,
    target: &'a str,
    permit: Option<vapor_store::local_health::Permit>,
    outcome: vapor_store::local_health::AccountOutcome,
    start: std::time::Instant,
    authentication: Option<std::time::Instant>,
    verification: Option<std::time::Instant>,
    authenticated_at: Option<std::time::Instant>,
    observed_at: Option<std::time::Instant>,
}

impl AccountChange<'_> {
    fn sample(&self, end: std::time::Instant) -> vapor_store::local_health::Sample {
        use vapor_store::local_health::Sample;
        let ms = |a: std::time::Instant, b: std::time::Instant| {
            u64::try_from(b.saturating_duration_since(a).as_millis()).unwrap_or(u64::MAX)
        };
        Sample::AccountChange {
            outcome: self.outcome,
            elapsed_ms: ms(self.start, end),
            check_ms: Some(ms(self.start, self.authentication.unwrap_or(end))),
            authentication_ms: self
                .authentication
                .map(|a| ms(a, self.authenticated_at.unwrap_or(end))),
            verification_ms: self
                .verification
                .map(|a| ms(a, self.observed_at.unwrap_or(end))),
        }
    }
}

impl Drop for AccountChange<'_> {
    fn drop(&mut self) {
        use vapor_store::local_health::Scope;
        let Some(permit) = self.permit.take() else {
            return;
        };
        let end = std::time::Instant::now();
        let sample = self.sample(end);
        let target = self.target.to_owned();
        self.writes.submit(move || {
            permit.record(
                Scope {
                    harness: Some(&target),
                    ..Scope::default()
                },
                sample,
                None,
            )
        });
    }
}

struct SlotSwitchGuard {
    state: DaemonState,
    provider: ProviderKind,
}

impl Drop for SlotSwitchGuard {
    fn drop(&mut self) {
        lock(&self.state.slot_switches().switching).remove(&self.provider);
    }
}

fn begin_switch(state: &DaemonState, provider: ProviderKind) -> Option<SlotSwitchGuard> {
    lock(&state.slot_switches().switching)
        .insert(provider)
        .then(|| SlotSwitchGuard {
            state: state.clone(),
            provider,
        })
}

// A login attempt tells us what happened at the provider. Only the operator
// can lift a hold. Keep the observation under any temporary restriction.
fn observe_login(
    ledger: &mut PoolLedger,
    row: AccountRecord,
    readiness: AccountReadiness,
) -> AccountRecord {
    if matches!(row.readiness, AccountReadiness::Held { .. }) {
        return row;
    }
    ledger
        .observe_account_readiness(&row.id, readiness)
        .expect("slot row is in the locked ledger")
}

// The browser can be open while an enrollment is removed or replaced.
// A pause, fresh meter or lease count must not invalidate the same login.
fn switching_row(ledger: &PoolLedger, marked: &AccountRecord) -> Option<AccountRecord> {
    let row = ledger.get_account(&marked.id)?;
    (row.provider == marked.provider
        && row.host_id == marked.host_id
        && row.pinned_host == marked.pinned_host
        && row.config_dir == marked.config_dir
        && row.facets.get(vapor_proto::EXCLUSIVE_SLOT_FACET)
            == marked.facets.get(vapor_proto::EXCLUSIVE_SLOT_FACET))
    .then(|| row.clone())
}

// Undo only our slot update. Keep holds, meters and other edits that
// arrived while the file or browser was busy.
fn restore_slot(row: &mut AccountRecord, original: Option<&serde_json::Value>) {
    if let Some(value) = original {
        row.facets
            .insert(EXCLUSIVE_SLOT_FACET.into(), value.clone());
    } else {
        row.facets.remove(EXCLUSIVE_SLOT_FACET);
    }
}

fn slot_meta(row: &AccountRecord) -> ExclusiveSlotMeta {
    ExclusiveSlotMeta::from_record(row).unwrap_or_else(|| ExclusiveSlotMeta {
        state: ExclusiveSlotState::Parked,
        email: ExclusiveSlotMeta::email_for(row),
        browser_profile: Some(ExclusiveSlotMeta::browser_profile_for(row)),
        last_active_at_secs: None,
        last_switch_error: None,
    })
}

fn internal_write(state: &DaemonState) -> Write<'_> {
    Write {
        host: &state.host_id().0,
        request_id: None,
        writer: "",
        trust: Trust::Internal,
        now: crate::notifications_v2::now(),
    }
}

fn notify_key(id: &AccountId) -> String {
    format!("{KEY_PREFIX}{}", id.0)
}

fn notify_switch_needed(state: &DaemonState, id: &AccountId, label: &str, reason: &str) {
    let Ok(db) = state.vapor_store() else {
        return;
    };
    let title = format!("Sign in required to switch Antigravity to {label}");
    let body = format!(
        "{reason} Run `vapor harness switch {}` to sign in through Vapor Browser.",
        id.0
    );
    let content = Content {
        kind: Kind::NeedsYou,
        need: Some(Need::Auth),
        origin: Origin {
            how: How::Declared,
            signal: "daemon".into(),
        },
        urgency: Urgency::Active,
        title,
        body: Some(body),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![RequestAction {
                id: "dismiss".into(),
                label: "Dismiss".into(),
                surfaces: Vec::new(),
            }],
            answer_path: AnswerPath::Mailbox,
            answer_action: None,
            purpose: None,
            expires: None,
        }),
        group: None,
        refs: Refs {
            harness: Some(id.0.clone()),
            ..Refs::default()
        },
    };
    if let Ok(Some(open)) = db.unresolved_notification(&notify_key(id))
        && open.content.title == content.title
        && open.content.body == content.body
    {
        return;
    }
    if let Ok(Ok(_)) = fresh_id().and_then(|new_id| {
        db.open_notification(internal_write(state), &new_id, &notify_key(id), content)
            .map(|r| r.map_err(|refused| format!("{refused:?}")))
    }) {
        crate::notifications_v2::note_written(state, &db);
    }
}

fn clear_switch_notification(state: &DaemonState, id: &AccountId) {
    let Ok(db) = state.vapor_store() else {
        return;
    };
    if let Ok(Some(row)) = db.unresolved_notification(&notify_key(id)) {
        let _ = db.notification_step(
            internal_write(state),
            &row.id,
            &Step::Resolve(Reason::Cleared),
        );
        crate::notifications_v2::note_written(state, &db);
    }
}

fn default_browser_client() -> Box<dyn BrowserTransport> {
    let url = resolve_browser_url();
    let token = resolve_browser_token();
    Box::new(HttpBrowserClient::new(&url, token.as_deref()))
}

fn fuel_governor_config_from_env() -> FuelGovernorConfig {
    let mut cfg = FuelGovernorConfig::default();
    if let Ok(raw) = std::env::var("VAPOR_INTERACTIVE_RESERVE_FUEL")
        && let Ok(fuel) = raw.trim().parse::<i64>()
        && fuel >= 0
    {
        cfg.interactive_reserve_microfuel = fuel.saturating_mul(1_000_000);
    }
    cfg
}

pub(crate) fn drain_strategy_from_env() -> DrainStrategy {
    match std::env::var("VAPOR_DRAIN_STRATEGY")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("spread") | Some("round_robin") => DrainStrategy::Spread,
        _ => DrainStrategy::SequentialDrain,
    }
}

impl DaemonState {
    /// Returns the active drain strategy for routing across healthy harnesses.
    pub(crate) fn drain_strategy(&self) -> DrainStrategy {
        drain_strategy_from_env()
    }

    /// Computes the live pool fuel horizon across active and parked harnesses and scheduled Missions.
    pub async fn pool_fuel_horizon(
        &self,
        provider_filter: Option<ProviderKind>,
    ) -> PoolFuelHorizon {
        let now = Self::now_secs();
        let accounts = self.snapshot().await.accounts;
        let demands = self.scheduled_mission_demands(now);
        let cfg = fuel_governor_config_from_env();
        evaluate_pool_horizon(&accounts, provider_filter, &demands, &cfg, now)
    }

    fn scheduled_mission_demands(&self, now: u64) -> Vec<ScheduledMissionDemand> {
        let Some(db) = self.vapor_store_if_open() else {
            return Vec::new();
        };
        let Ok(missions) = db.missions(&self.host_id().0, None, 200, now) else {
            return Vec::new();
        };
        let mut demands = Vec::new();
        for mission in missions {
            if mission.status != MissionStatus::Active {
                continue;
            }
            let due_at_secs = if mission.pending_wake {
                Some(now)
            } else {
                match mission.brief.wake {
                    MissionWake::At { at_secs } => Some(at_secs),
                    MissionWake::Interval { next_at_secs, .. } => Some(next_at_secs),
                    MissionWake::Event { .. }
                    | MissionWake::Question { .. }
                    | MissionWake::Manual => None,
                }
            };
            if let Some(due_at_secs) = due_at_secs {
                demands.push(ScheduledMissionDemand {
                    mission_id: mission.id.clone(),
                    due_at_secs,
                    estimated_microfuel: mission.brief.estimate_microfuel,
                    work_class: mission.pass_work_class(),
                });
            }
        }
        demands
    }

    /// Loads summarized health metrics for every harness in `accounts` from `vapor-store`.
    pub(crate) fn load_health_summaries(
        &self,
        accounts: &[AccountRecord],
        now_secs: u64,
    ) -> BTreeMap<AccountId, HarnessHealthSummary> {
        let since = now_secs.saturating_sub(LONG_HEALTH_WINDOW_SECS);
        let events = self
            .vapor_store_if_open()
            .and_then(|db| db.load_harness_health_events(since).ok())
            .unwrap_or_default();
        let mut map = BTreeMap::new();
        for acc in accounts {
            let summary = summarize_harness_health(acc, &events, now_secs);
            map.insert(acc.id.clone(), summary);
        }
        map
    }

    /// Builds a side-by-side health comparison report across all enrolled harnesses plus the live fuel horizon.
    pub async fn health_comparison_report(
        &self,
        provider_filter: Option<ProviderKind>,
    ) -> HealthComparisonReport {
        let now = Self::now_secs();
        let accounts = self.snapshot().await.accounts;
        let summaries = self.load_health_summaries(&accounts, now);
        let harnesses = accounts
            .iter()
            .filter(|acc| provider_filter.is_none_or(|p| acc.provider == p))
            .filter_map(|acc| summaries.get(&acc.id).cloned())
            .collect();
        let pool_horizon = self.pool_fuel_horizon(provider_filter).await;
        HealthComparisonReport {
            generated_at_secs: now,
            harnesses,
            pool_horizon,
        }
    }

    /// Persists one health or quota-yield observation for `account_id` and returns its updated summary.
    pub async fn record_harness_health_signal(
        &self,
        account_id: &AccountId,
        req: RecordHealthSignalRequest,
    ) -> io::Result<Option<HarnessHealthSummary>> {
        let now = Self::now_secs();
        let account = {
            let snapshot = self.snapshot().await;
            snapshot.accounts.into_iter().find(|a| a.id == *account_id)
        };
        let Some(account) = account else {
            return Ok(None);
        };
        let event = HarnessHealthEvent {
            account_id: account.id.clone(),
            provider: account.provider,
            recorded_at_secs: req.recorded_at_secs.unwrap_or(now).min(now),
            kind: req.kind,
            value: req.value,
        };
        let db = self.vapor_store().map_err(io::Error::other)?;
        db.record_harness_health_event_at(&event, now)
            .map_err(io::Error::other)?;
        let since = now.saturating_sub(LONG_HEALTH_WINDOW_SECS);
        let events = db
            .load_harness_health_events_for(&account.id, since)
            .map_err(io::Error::other)?;
        Ok(Some(summarize_harness_health(&account, &events, now)))
    }

    /// Best-effort helper to record an internal health observation without failing callers.
    pub(crate) fn record_internal_health_event(
        &self,
        account_id: &AccountId,
        provider: ProviderKind,
        kind: HarnessHealthEventKind,
        value: i64,
    ) {
        let Some(db) = self.vapor_store_if_open() else {
            return;
        };
        let _ = db.record_harness_health_event(&HarnessHealthEvent {
            account_id: account_id.clone(),
            provider,
            recorded_at_secs: Self::now_secs(),
            kind,
            value,
        });
    }

    /// Checks whether an exclusive-slot provider on this host should automatically switch to a parked harness.
    pub(crate) async fn maybe_auto_switch_exclusive_slot(&self, now_secs: u64) {
        if !self.slot_switches().auto.load(Ordering::Relaxed) {
            return;
        }
        let snapshot = self.snapshot().await;
        let health = self.load_health_summaries(&snapshot.accounts, now_secs);
        let excluded: Vec<AccountId> = lock(&self.slot_switches().failed)
            .iter()
            .filter(|(_, (failed_at, _))| {
                now_secs.saturating_sub(*failed_at) < AUTO_SWITCH_RETRY_SECS
            })
            .map(|(id, _)| id.clone())
            .collect();
        let plan = plan_slot_switch(
            &snapshot.accounts,
            &snapshot.leases,
            &health,
            ProviderKind::Antigravity,
            self.host_id(),
            now_secs,
            &excluded,
        );
        if let SlotSwitchPlan::SwitchTo { to, .. } = plan {
            let state = self.clone();
            crate::spawn_background(async move {
                let _ = state.switch_exclusive_slot(&to, false).await;
            });
        }
    }

    // Called with the ledger write lock. A full enrollment can carry an
    // old Switching marker or infer Active while both logins are Switching.
    // Keep the new identity, but only the verified switch may activate it.
    pub(crate) fn park_during_switch(&self, row: &mut AccountRecord) -> bool {
        if row.provider.concurrency_mode() != ProviderConcurrency::ExclusiveHostSlot
            || !lock(&self.slot_switches().switching).contains(&row.provider)
            || !crate::trail::local_enrollment(row, self.host_id())
        {
            return false;
        }
        let mut meta = slot_meta(row);
        meta.state = ExclusiveSlotState::Parked;
        meta.apply_to_record(row);
        true
    }

    /// Switches this host's exclusive login slot to `target_id` using Vapor Browser.
    pub async fn switch_exclusive_slot(
        &self,
        target_id: &AccountId,
        interactive: bool,
    ) -> io::Result<SwitchSlotResponse> {
        let bin = crate::probe::resolve_agy_bin();
        let driver = Arc::new(AgySlotAuthDriver::new(bin.clone()));
        let home = self.effective_home_dir();
        let observe_email = Arc::new(move || {
            let bin = bin.clone();
            let home = home.clone();
            Box::pin(async move {
                crate::agy_login::observe(&bin, &home)
                    .await
                    .map(|login| login.email().to_ascii_lowercase())
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        });
        self.switch_exclusive_slot_with(
            target_id,
            interactive,
            driver,
            default_browser_client,
            observe_email,
        )
        .await
    }

    /// Testable exclusive-slot switcher with injectable driver, Vapor Browser client, and email observer.
    // spec[impl harness.slot.exclusive-switching]
    pub(crate) async fn switch_exclusive_slot_with<F, O>(
        &self,
        target_id: &AccountId,
        interactive: bool,
        driver: Arc<dyn SlotAuthDriver>,
        browser_factory: F,
        observe_email: Arc<O>,
    ) -> io::Result<SwitchSlotResponse>
    where
        F: Fn() -> Box<dyn BrowserTransport> + Send + Sync + 'static,
        O: Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        use vapor_store::local_health::AccountOutcome;
        let mut change = AccountChange {
            writes: self.health_writes(),
            target: &target_id.0,
            permit: self.begin_observation().await,
            outcome: AccountOutcome::Refused,
            start: std::time::Instant::now(),
            authentication: None,
            verification: None,
            authenticated_at: None,
            observed_at: None,
        };
        // Check holds and live leases under the same lock that marks the slot
        // Switching. The browser runs after we release it.
        let mut ledger = self.ledger().write().await;
        let now = Self::now_secs();
        let Some(mut target) = ledger.accounts_at(now).find(|acc| acc.id == *target_id) else {
            return Ok(SwitchSlotResponse {
                account_id: target_id.clone(),
                provider: ProviderKind::Antigravity,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some(format!("Harness `{}` is not registered.", target_id.0)),
            });
        };

        if target.provider.concurrency_mode() != ProviderConcurrency::ExclusiveHostSlot {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some(format!(
                    "{} harnesses run concurrently and do not need a host slot switch.",
                    target.provider.as_str()
                )),
            });
        }

        if !crate::trail::local_enrollment(&target, self.host_id()) {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some("This harness is pinned to a different host.".into()),
            });
        }

        if operator_hold(&target.readiness) {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some("Unhold this harness before switching to it.".into()),
            });
        }

        // As in snapshot_with_facets, use the registered slot email for a switch.
        let target_row = target.clone();
        target.facets.remove(vapor_proto::NATIVE_LOGIN);
        let Some(expected_email) = ExclusiveSlotMeta::email_for(&target) else {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some(
                    "Register the harness's email (`vapor harness add ... --email <email>`) before switching."
                        .into(),
                ),
            });
        };

        let Some(_guard) = begin_switch(self, target.provider) else {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: None,
                email: Some(expected_email),
                reason: Some("Another slot switch is already running on this host.".into()),
            });
        };

        let browser_profile = ExclusiveSlotMeta::browser_profile_for(&target);

        let target_was_active = slot_meta(&target).state == ExclusiveSlotState::Active;
        let (previous_id, marked_rows) = {
            let live_leases = ledger
                .leases()
                .filter(|lease| {
                    lease.provider == target.provider
                        && lease.expires_at_secs > now
                        // A local wrapper can use a hostname or "local" for
                        // placement instead of the daemon's installation ID.
                        && (lease.host_id == *self.host_id() || self.local_leases().includes(lease))
                })
                .count();
            let local = || {
                ledger.accounts().filter(|acc| {
                    acc.provider == target.provider
                        && crate::trail::local_enrollment(acc, self.host_id())
                })
            };
            let previous = vapor_providers::antigravity::native_owner(local())
                .filter(|prev| prev.id != target.id);
            // A local observation cannot register a return address for a legacy login.
            if let Some(owner) = previous
                && vapor_providers::import::is_local_antigravity_id(&owner.id.0)
                && ExclusiveSlotMeta::from_record(owner)
                    .and_then(|meta| meta.email)
                    .is_none_or(|email| email.trim().is_empty())
            {
                return Ok(SwitchSlotResponse {
                    account_id: target.id,
                    provider: target.provider,
                    switched: false,
                    previous_account_id: Some(owner.id.clone()),
                    email: Some(expected_email),
                    reason: Some(format!(
                        "Register the current login before switching so you can switch back. Run `vapor harness add --id {} --provider agy --email <email>`.",
                        owner.id.0
                    )),
                });
            }
            let previous_id = previous.map(|prev| prev.id.clone());
            if live_leases > 0 {
                let noun = if live_leases == 1 { "lease" } else { "leases" };
                return Ok(SwitchSlotResponse {
                    account_id: target.id,
                    provider: target.provider,
                    switched: false,
                    previous_account_id: previous_id,
                    email: Some(expected_email),
                    reason: Some(format!(
                        "{live_leases} active session {noun} still hold this host's {} slot. Drain or finish before switching.",
                        target.provider.as_str()
                    )),
                });
            }
            change.outcome = AccountOutcome::Failed;
            // An ambiguous owner does not mean the slot is empty. Multiple
            // active registrations and older imports can all name this login.
            let marked: Vec<_> = local()
                .filter(|row| {
                    row.id != target.id
                        && ExclusiveSlotMeta::from_record(row)
                            .is_none_or(|m| m.state != ExclusiveSlotState::Parked)
                })
                .cloned()
                .chain([target_row])
                .map(|mut row| {
                    let mut meta = slot_meta(&row);
                    if row.id == target.id {
                        meta.email = Some(expected_email.clone());
                        meta.browser_profile = Some(browser_profile.clone());
                        meta.last_switch_error = None;
                    }
                    let original = row.facets.remove(EXCLUSIVE_SLOT_FACET);
                    meta.state = ExclusiveSlotState::Switching;
                    meta.apply_to_record(&mut row);
                    (row, original)
                })
                .collect();
            for (row, _) in &marked {
                ledger.upsert_account(row.clone());
            }
            (previous_id, marked)
        };
        drop(ledger);
        if let Err(error) = self.persist().await {
            // No browser work has begun. A failed write must not strand
            // the live pool in Switching until the next daemon restart.
            let mut ledger = self.ledger().write().await;
            for (marked, original) in &marked_rows {
                if let Some(mut row) = switching_row(&ledger, marked) {
                    restore_slot(&mut row, original.as_ref());
                    ledger.upsert_account(row);
                }
            }
            return Err(error);
        }
        for (row, _) in &marked_rows {
            self.emit_event(PoolEvent::AccountUpdated(row.clone()));
        }

        let home = self.effective_home_dir();
        let label = target.label.clone();
        change.authentication = Some(std::time::Instant::now());
        let expected_for_worker = expected_email.clone();
        let profile_for_worker = browser_profile.clone();
        let state_for_cancel = self.clone();

        // Run browser preflight BEFORE signing out the working login. Track whether
        // sign_out already ran so a post-sign-out failure never leaves `previous` marked Active.
        let switch_outcome: Result<Result<(), (SwitchFailure, bool)>, String> =
            crate::blocking::run(move || {
                let browser = browser_factory();
                let cancelled = move || state_for_cancel.event_log().is_closing();
                let req = SlotSwitchTarget {
                    browser_profile: &profile_for_worker,
                    label: &label,
                    email: &expected_for_worker,
                    interactive,
                    cancelled: &cancelled,
                };
                if let Err(failure) = driver.preflight(browser.as_ref(), &req) {
                    return Err((failure, false));
                }
                if let Err(err) = driver.sign_out(&home) {
                    return Err((SwitchFailure::new(err), true));
                }
                driver
                    .sign_in(browser.as_ref(), &home, &req, &mut |_| {})
                    .map_err(|failure| (failure, true))
            })
            .await
            .map_err(|err| format!("slot switch worker failed: {err}"));

        change.authenticated_at = Some(std::time::Instant::now());
        let failure_and_signed_out = match switch_outcome {
            Ok(Ok(())) => {
                change.verification = Some(std::time::Instant::now());
                let observed = (observe_email)().await;
                change.observed_at = Some(std::time::Instant::now());
                match observed {
                    Some(found) if found == expected_email => None,
                    Some(found) => {
                        change.outcome = AccountOutcome::WrongAccount;
                        let reason = format!(
                            "Antigravity signed in as `{found}` instead of `{expected_email}`."
                        );
                        Some((SwitchFailure::new(reason), true))
                    }
                    None => {
                        change.outcome = AccountOutcome::Unconfirmed;
                        Some((
                            SwitchFailure::new(
                                "Antigravity did not report an active sign-in after switching.",
                            ),
                            true,
                        ))
                    }
                }
            }
            Ok(Err((failure, signed_out))) => Some((failure, signed_out)),
            Err(worker_err) => Some((SwitchFailure::new(worker_err), true)),
        };

        let mut ledger = self.ledger().write().await;
        let pending: Vec<_> = marked_rows
            .iter()
            .filter_map(|(row, original)| {
                switching_row(&ledger, row).map(|current| (current, original))
            })
            .collect();
        let enrollment_changed = pending.len() != marked_rows.len();
        let failure_and_signed_out = if enrollment_changed {
            let signed_out = failure_and_signed_out.is_none_or(|(_, signed_out)| signed_out);
            Some((
                SwitchFailure::new(
                    "A harness changed during sign-in. Check the active login before retrying.",
                ),
                signed_out,
            ))
        } else {
            failure_and_signed_out
        };

        if let Some((failure, signed_out)) = failure_and_signed_out {
            let mut restored = Vec::new();
            for (mut row, original) in pending {
                // On a retry the target is itself the previous login. Once
                // sign-out started, neither path may restore a ready owner.
                let was_active = row.id != target.id || target_was_active;
                if was_active && signed_out {
                    row = observe_login(&mut ledger, row, AccountReadiness::SignedOut);
                }
                if row.id == target.id || signed_out {
                    let mut meta = slot_meta(&row);
                    meta.state = if was_active && !signed_out {
                        ExclusiveSlotState::Active
                    } else {
                        ExclusiveSlotState::Parked
                    };
                    if row.id == target.id {
                        meta.last_switch_error = Some(failure.reason.clone());
                    }
                    meta.apply_to_record(&mut row);
                } else {
                    restore_slot(&mut row, original.as_ref());
                }
                ledger.upsert_account(row.clone());
                restored.push(row);
            }
            drop(ledger);
            if signed_out {
                self.invalidate_native_login().await;
            }
            if !enrollment_changed {
                self.record_internal_health_event(
                    &target.id,
                    target.provider,
                    HarnessHealthEventKind::AuthFailure,
                    1,
                );
                lock(&self.slot_switches().failed).insert(
                    target.id.clone(),
                    (Self::now_secs(), failure.reason.clone()),
                );
            }
            self.persist().await?;
            for row in restored {
                self.emit_event(PoolEvent::AccountUpdated(row));
            }
            if !enrollment_changed && !interactive && failure.sign_in {
                notify_switch_needed(self, &target.id, &target.label, &failure.reason);
            }
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: previous_id,
                email: Some(expected_email),
                reason: Some(failure.reason),
            });
        }

        // The target now owns the slot. A new hold can still prevent routing to it.
        let committed_at = Self::now_secs();
        let updated_rows = {
            let mut changed = Vec::new();
            let host = self.host_id().clone();
            let peers: Vec<AccountRecord> = ledger
                .accounts()
                .filter(|acc| {
                    acc.provider == target.provider && crate::trail::local_enrollment(acc, &host)
                })
                .cloned()
                .collect();
            for mut peer in peers {
                let mut meta = slot_meta(&peer);
                if peer.id == target.id {
                    meta.state = ExclusiveSlotState::Active;
                    meta.email = Some(expected_email.clone());
                    meta.browser_profile = Some(browser_profile.clone());
                    meta.last_active_at_secs = Some(committed_at);
                    meta.last_switch_error = None;
                    peer = observe_login(&mut ledger, peer, AccountReadiness::Ready);
                } else {
                    meta.state = ExclusiveSlotState::Parked;
                }
                meta.apply_to_record(&mut peer);
                ledger.upsert_account(peer.clone());
                changed.push(peer);
            }
            changed
        };
        drop(ledger);

        self.invalidate_native_login().await;
        lock(&self.slot_switches().failed).remove(&target.id);
        clear_switch_notification(self, &target.id);
        self.persist().await?;
        for row in updated_rows {
            self.emit_event(PoolEvent::AccountUpdated(row));
        }

        change.outcome = AccountOutcome::Verified;
        Ok(SwitchSlotResponse {
            account_id: target.id,
            provider: target.provider,
            switched: true,
            previous_account_id: previous_id,
            email: Some(expected_email),
            reason: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use vapor_proto::{
        AcquireLeaseRequest, BasisPoints, HostId, ModelTier, QuotaWindow, SessionId, UsageSnapshot,
    };

    // spec[verify health.sample.evidence]
    #[test]
    fn switching_stages_stop_at_the_driver_and_probe_replies() {
        use vapor_store::local_health::{AccountOutcome, Sample};
        let start = std::time::Instant::now();
        let at = |n| start + std::time::Duration::from_millis(n);
        let mut attempt = AccountChange {
            writes: &crate::blocking::HealthWrites::default(),
            target: "fixture",
            permit: None,
            start,
            outcome: AccountOutcome::Failed,
            authentication: Some(at(10)),
            authenticated_at: Some(at(43)),
            verification: None,
            observed_at: None,
        };
        // Restoring the ledger and notifying the owner are part of the total.
        assert_eq!(
            attempt.sample(at(150)),
            Sample::AccountChange {
                outcome: AccountOutcome::Failed,
                elapsed_ms: 150,
                check_ms: Some(10),
                authentication_ms: Some(33),
                verification_ms: None,
            }
        );
        attempt.outcome = AccountOutcome::Verified;
        attempt.verification = Some(at(45));
        attempt.observed_at = Some(at(54));
        assert_eq!(
            attempt.sample(at(110)),
            Sample::AccountChange {
                outcome: AccountOutcome::Verified,
                elapsed_ms: 110,
                check_ms: Some(10),
                authentication_ms: Some(33),
                verification_ms: Some(9),
            }
        );
    }

    #[derive(Default)]
    struct FakeDriver {
        sign_outs: AtomicUsize,
        sign_ins: AtomicUsize,
        fail: Option<SwitchFailure>,
    }

    impl SlotAuthDriver for FakeDriver {
        fn sign_out(&self, _home_dir: &std::path::Path) -> Result<(), String> {
            self.sign_outs.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn sign_in(
            &self,
            _browser: &dyn BrowserTransport,
            _home_dir: &std::path::Path,
            _target: &SlotSwitchTarget<'_>,
            _progress: &mut dyn FnMut(vapor_providers::agy_login::SwitchProgress),
        ) -> Result<(), SwitchFailure> {
            self.sign_ins.fetch_add(1, Ordering::Relaxed);
            if let Some(err) = &self.fail {
                Err(err.clone())
            } else {
                Ok(())
            }
        }
    }

    #[derive(Clone, Copy)]
    enum DummyBrowser {
        Online,
        Offline,
    }
    impl BrowserTransport for DummyBrowser {
        fn list_connected_profiles(
            &self,
            _deadline: std::time::Instant,
        ) -> Result<Vec<String>, String> {
            match self {
                Self::Online => Ok(vec!["antigravity:two".into()]),
                Self::Offline => Err("offline".into()),
            }
        }
        fn open_tab(
            &self,
            _url: &str,
            _profile: &str,
            _deadline: std::time::Instant,
        ) -> Result<String, String> {
            Ok("t".into())
        }
        fn eval_js(
            &self,
            _tab_id: &str,
            _expression: &str,
            _deadline: std::time::Instant,
        ) -> Result<serde_json::Value, String> {
            Ok(serde_json::Value::Null)
        }
        fn close_tab(&self, _tab_id: &str) {}
        fn show_window(
            &self,
            _tab_id: &str,
            _visible: bool,
            _message: Option<&str>,
            _deadline: std::time::Instant,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    fn make_agy(
        id: &str,
        email: &str,
        host: &HostId,
        state: ExclusiveSlotState,
        used_pct: u8,
    ) -> AccountRecord {
        let mut rec = AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Antigravity,
            host_id: Some(host.clone()),
            pinned_host: Some(host.clone()),
            config_dir: None,
            readiness: if used_pct >= 100 {
                AccountReadiness::Limited {
                    resets_at_secs: Some(DaemonState::now_secs() + 3_600),
                    reason: "limit".into(),
                }
            } else {
                AccountReadiness::Ready
            },
            usage: Some(UsageSnapshot {
                observed_at_secs: DaemonState::now_secs(),
                five_hour: Some(QuotaWindow {
                    used: BasisPoints::from_percent(used_pct),
                    resets_at_secs: Some(DaemonState::now_secs() + 3_600),
                    window_secs: 18_000,
                }),
                weekly: None,
                groups: vec![],
                earned_reset_available: false,
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        };
        ExclusiveSlotMeta {
            state,
            email: Some(email.into()),
            browser_profile: Some(id.into()),
            last_active_at_secs: None,
            last_switch_error: None,
        }
        .apply_to_record(&mut rec);
        rec
    }

    type Email = std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>;

    async fn switch_fixture(dir: &std::path::Path) -> (DaemonState, AccountId, AccountId) {
        let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
            .with_host_id(HostId("test-installation".into()));
        let a = make_agy(
            "antigravity:one",
            "one@example.com",
            state.host_id(),
            ExclusiveSlotState::Active,
            50,
        );
        let b = make_agy(
            "antigravity:two",
            "two@example.com",
            state.host_id(),
            ExclusiveSlotState::Parked,
            0,
        );
        // Seed the ledger once. The operations under test do the disk writes.
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(a.clone());
            ledger.upsert_account(b.clone());
        }
        (state, a.id, b.id)
    }

    fn confirmed() -> Email {
        Box::pin(async { Some("two@example.com".into()) })
    }

    async fn use_local_pin(state: &DaemonState, id: &AccountId) {
        let mut row = state.ledger().read().await.get_account(id).unwrap().clone();
        row.pinned_host = Some(HostId("local".into()));
        state.upsert_account(row).await.unwrap();
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn switching_away_from_an_unregistered_local_owner_preserves_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
        let mut owner = make_agy(
            "agy:local",
            "",
            state.host_id(),
            ExclusiveSlotState::Active,
            0,
        );
        let mut meta = slot_meta(&owner);
        meta.email = None;
        meta.apply_to_record(&mut owner);
        owner.facets.insert(
            vapor_proto::NATIVE_LOGIN.into(),
            serde_json::json!({"email":"local@example.com"}),
        );
        let target = make_agy(
            "agy:two",
            "two@example.com",
            state.host_id(),
            ExclusiveSlotState::Parked,
            0,
        );
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(owner.clone());
            ledger.upsert_account(target.clone());
        }
        let driver = Arc::new(FakeDriver::default());
        let result = state
            .switch_exclusive_slot_with(
                &target.id,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                Arc::new(confirmed),
            )
            .await
            .unwrap();
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);
        assert!(!result.switched);
        assert!(result.reason.unwrap().contains("--id agy:local"));
        assert_eq!(
            state.ledger().read().await.get_account(&owner.id),
            Some(&owner)
        );
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_hold_refuses_a_switch_before_signing_out() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, target) = switch_fixture(dir.path()).await;
        let driver = Arc::new(FakeDriver::default());
        let now = DaemonState::now_secs();
        for until in [Some(now + 3_600), None, Some(now)] {
            state
                .hold_account_until(&target, "pause".into(), until)
                .await
                .unwrap();
            let result = state
                .switch_exclusive_slot_with(
                    &target,
                    true,
                    driver.clone(),
                    || Box::new(DummyBrowser::Online),
                    Arc::new(confirmed),
                )
                .await
                .unwrap();
            let expired = until == Some(now);
            assert_eq!(result.switched, expired, "{:?}", result.reason);
            assert_eq!(
                driver.sign_outs.load(Ordering::Relaxed),
                usize::from(expired)
            );
            assert_eq!(
                driver.sign_ins.load(Ordering::Relaxed),
                usize::from(expired)
            );
        }
    }

    // Check the durable state too. A presentation snapshot omits the login
    // saved underneath a timed hold.
    async fn check_held_slot(
        dir: &std::path::Path,
        id: &AccountId,
        slot: ExclusiveSlotState,
        until: Option<u64>,
        after: AccountReadiness,
    ) {
        let state = DaemonState::load_or_new(Default::default(), Some(dir.join("pool.json")), None)
            .unwrap();
        let ledger = state.ledger().read().await;
        let row = ledger.get_account(id).unwrap();
        assert_eq!(ExclusiveSlotMeta::from_record(row).unwrap().state, slot);
        assert_eq!(
            row.readiness,
            vapor_core::ranking::hold_readiness("pause".into(), until)
        );
        if let Some(deadline) = until {
            let at = |now| {
                ledger
                    .accounts_at(now)
                    .find(|a| a.id == *id)
                    .unwrap()
                    .readiness
            };
            assert_eq!(at(deadline - 1), row.readiness);
            assert_eq!(at(deadline), after);
        }
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_hold_during_verification_survives_success_and_wrong_account() {
        let deadline = Some(DaemonState::now_secs() + 3_600);
        for (retry, until) in [
            (false, deadline),
            (false, None),
            (true, deadline),
            (true, None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (state, active, parked) = switch_fixture(dir.path()).await;
            // The driver always reports "two". Reauthenticating "one" will fail.
            let target = if retry {
                use_local_pin(&state, &active).await;
                active
            } else {
                state
                    .ledger()
                    .write()
                    .await
                    .set_account_readiness(&parked, AccountReadiness::SignedOut)
                    .unwrap();
                parked
            };
            let observe = {
                let state = state.clone();
                let target = target.clone();
                Arc::new(move || {
                    let state = state.clone();
                    let target = target.clone();
                    Box::pin(async move {
                        state
                            .hold_account_until(&target, "pause".into(), until)
                            .await
                            .unwrap();
                        confirmed().await
                    }) as Email
                })
            };
            let result = state
                .switch_exclusive_slot_with(
                    &target,
                    true,
                    Arc::new(FakeDriver::default()),
                    || Box::new(DummyBrowser::Online),
                    observe,
                )
                .await
                .unwrap();
            assert_eq!(result.switched, !retry);
            let (slot, after) = if retry {
                assert!(result.reason.unwrap().contains("instead of"));
                (ExclusiveSlotState::Parked, AccountReadiness::SignedOut)
            } else {
                (ExclusiveSlotState::Active, AccountReadiness::Ready)
            };
            check_held_slot(dir.path(), &target, slot, until, after).await;
        }
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_failed_switch_keeps_the_previous_hold_and_records_the_sign_out() {
        use DummyBrowser::{Offline, Online};
        let until = Some(DaemonState::now_secs() + 3_600);
        for (browser, fail_sign_in) in [(Offline, false), (Online, true), (Online, false)] {
            let dir = tempfile::tempdir().unwrap();
            let (state, old, target) = switch_fixture(dir.path()).await;
            use_local_pin(&state, &old).await;
            state
                .hold_account_until(&old, "pause".into(), until)
                .await
                .unwrap();
            let driver = Arc::new(FakeDriver {
                fail: fail_sign_in.then(|| SwitchFailure::new("failed")),
                ..Default::default()
            });
            let result = state
                .switch_exclusive_slot_with(
                    &target,
                    true,
                    driver.clone(),
                    move || Box::new(browser),
                    Arc::new(|| Box::pin(async { None }) as Email),
                )
                .await
                .unwrap();
            assert!(!result.switched);
            let (count, slot, after) = match browser {
                Offline => (0, ExclusiveSlotState::Active, AccountReadiness::Ready),
                Online => (1, ExclusiveSlotState::Parked, AccountReadiness::SignedOut),
            };
            assert_eq!(driver.sign_outs.load(Ordering::Relaxed), count);
            check_held_slot(dir.path(), &old, slot, until, after).await;
        }
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_switch_cannot_commit_to_a_reused_account_id() {
        // Verify a new target, retry the current login, or replace the
        // previous enrollment while confirmation is outstanding.
        let until = Some(DaemonState::now_secs() + 3_600);
        for (retry, replace_previous) in [(true, false), (false, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let (state, active, parked) = switch_fixture(dir.path()).await;
            let target = if retry { &active } else { &parked };
            let replaced = if replace_previous { &active } else { target };
            let observe = {
                let state = state.clone();
                let id = replaced.clone();
                Arc::new(move || {
                    let state = state.clone();
                    let id = id.clone();
                    Box::pin(async move {
                        state.remove_account(&id, false).await.unwrap();
                        let replacement = make_agy(
                            &id.0,
                            "replacement@example.com",
                            state.host_id(),
                            ExclusiveSlotState::Parked,
                            0,
                        );
                        state.upsert_account(replacement).await.unwrap();
                        state
                            .hold_account_until(&id, "pause".into(), until)
                            .await
                            .unwrap();
                        if replace_previous {
                            None
                        } else {
                            confirmed().await
                        }
                    }) as Email
                })
            };
            let result = state
                .switch_exclusive_slot_with(
                    target,
                    true,
                    Arc::new(FakeDriver::default()),
                    || Box::new(DummyBrowser::Online),
                    observe,
                )
                .await
                .unwrap();
            assert!(!result.switched);
            check_held_slot(
                dir.path(),
                replaced,
                ExclusiveSlotState::Parked,
                until,
                AccountReadiness::Ready,
            )
            .await;
            let ledger = state.ledger().read().await;
            let current = slot_meta(ledger.get_account(replaced).unwrap());
            assert_eq!(current.email.as_deref(), Some("replacement@example.com"));
            assert!(current.last_switch_error.is_none());
            assert!(
                ledger
                    .accounts()
                    .all(|row| slot_meta(row).state != ExclusiveSlotState::Switching)
            );
        }
    }

    async fn ambiguous_slot(
        dir: &std::path::Path,
    ) -> (DaemonState, AccountId, AccountId, AccountRecord) {
        let (state, a, b) = switch_fixture(dir).await;
        // Adding B with --host local can miss A without a pin.
        let mut ledger = state.ledger().write().await;
        let mut first = ledger.get_account(&a).unwrap().clone();
        first.host_id = None;
        first.pinned_host = None;
        ledger.upsert_account(first.clone());
        let mut second = ledger.get_account(&b).unwrap().clone();
        second.host_id = None;
        second.pinned_host = Some(HostId("local".into()));
        let mut meta = slot_meta(&second);
        meta.state = ExclusiveSlotState::Active;
        meta.apply_to_record(&mut second);
        ledger.upsert_account(second);
        drop(ledger);
        // A previous import can also address this login without slot metadata.
        let mut legacy = first;
        legacy.id = AccountId("antigravity:local".into());
        legacy.pinned_host = Some(HostId(crate::state::local_hostname()));
        legacy.facets.clear();
        let imported = state.upsert_account(legacy).await.unwrap();
        (state, a, b, imported)
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_failed_first_write_restores_the_live_pool_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, target, _) = ambiguous_slot(dir.path()).await;
        let path = dir.path().join("pool.json");
        let saved = crate::state::load_snapshot(&path).unwrap();
        // Make the atomic rename fail, even when running as root.
        std::fs::rename(&path, dir.path().join("saved.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        let driver = Arc::new(FakeDriver::default());
        state
            .switch_exclusive_slot_with(
                &target,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                Arc::new(confirmed),
            )
            .await
            .unwrap_err();
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);
        let ledger = state.ledger().read().await;
        assert_eq!(
            ledger.accounts().cloned().collect::<Vec<_>>(),
            saved.accounts
        );
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_failed_preflight_keeps_an_ambiguous_slot_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (state, a, b, imported) = ambiguous_slot(dir.path()).await;
        let preflight = state
            .switch_exclusive_slot_with(
                &b,
                true,
                Arc::new(FakeDriver::default()),
                || Box::new(DummyBrowser::Offline),
                Arc::new(confirmed),
            )
            .await
            .unwrap();
        assert!(!preflight.switched);
        let ledger = state.ledger().read().await;
        assert_eq!(ledger.get_account(&imported.id), Some(&imported));
        for id in [&a, &b] {
            assert_eq!(
                slot_meta(ledger.get_account(id).unwrap()).state,
                ExclusiveSlotState::Active
            );
        }
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn a_switch_blocks_every_local_name_even_without_a_unique_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, b, _) = ambiguous_slot(dir.path()).await;
        let observe = {
            let state = state.clone();
            Arc::new(move || {
                let state = state.clone();
                Box::pin(async move {
                    let ledger = state.ledger().read().await;
                    for row in ledger.accounts() {
                        assert_eq!(
                            slot_meta(row).state,
                            ExclusiveSlotState::Switching,
                            "{}",
                            row.id.0
                        );
                    }
                    None
                }) as Email
            })
        };
        let failed = state
            .switch_exclusive_slot_with(
                &b,
                true,
                Arc::new(FakeDriver::default()),
                || Box::new(DummyBrowser::Online),
                observe,
            )
            .await
            .unwrap();
        assert!(!failed.switched);
        assert!(failed.previous_account_id.is_none());
        let ledger = state.ledger().read().await;
        for row in ledger.accounts() {
            assert_eq!(slot_meta(row).state, ExclusiveSlotState::Parked);
            assert_eq!(row.readiness, AccountReadiness::SignedOut);
        }
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn an_import_during_a_switch_parks_only_the_local_login() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = switch_fixture(dir.path()).await;
        let _guard = begin_switch(&state, ProviderKind::Antigravity).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        let (response, _) = state
            .reconcile_local_accounts(&home, vapor_providers::onboarding::Reconcile::Import)
            .await
            .unwrap();
        let local = response
            .imported
            .iter()
            .find(|row| row.id.0 == "agy:local")
            .unwrap();
        assert_eq!(slot_meta(local).state, ExclusiveSlotState::Parked);
        assert_eq!(
            state.ledger().read().await.get_account(&local.id),
            Some(local)
        );

        let other = make_agy(
            "antigravity:other",
            "other@example.com",
            &HostId("another-installation".into()),
            ExclusiveSlotState::Active,
            0,
        );
        let stored = state.upsert_account(other).await.unwrap();
        assert_eq!(slot_meta(&stored).state, ExclusiveSlotState::Active);
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn editing_the_profile_during_sign_in_cannot_leave_it_switching() {
        edit_during_switch(false).await;
    }

    // spec[verify harness.slot.exclusive-switching]
    #[tokio::test]
    async fn adding_a_login_during_sign_in_cannot_activate_it() {
        edit_during_switch(true).await;
    }

    async fn edit_during_switch(replace: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, target) = switch_fixture(dir.path()).await;
        let observe = {
            let state = state.clone();
            let id = target.clone();
            Arc::new(move || {
                let state = state.clone();
                let id = id.clone();
                Box::pin(async move {
                    let mut row = state
                        .ledger()
                        .read()
                        .await
                        .get_account(&id)
                        .unwrap()
                        .clone();
                    if replace {
                        state.remove_account(&id, false).await.unwrap();
                        // A new registration can see no Active peer during the switch.
                        row = make_agy(
                            &id.0,
                            "new@example.com",
                            state.host_id(),
                            ExclusiveSlotState::Active,
                            0,
                        );
                    } else {
                        row.facets.clear();
                        row.config_dir = Some("edited-profile".into());
                    }
                    let saved = state.upsert_account(row).await.unwrap();
                    assert_ne!(slot_meta(&saved).state, ExclusiveSlotState::Active);
                    confirmed().await
                }) as Email
            })
        };
        let result = state
            .switch_exclusive_slot_with(
                &target,
                true,
                Arc::new(FakeDriver::default()),
                || Box::new(DummyBrowser::Online),
                observe,
            )
            .await
            .unwrap();
        assert!(!result.switched);
        // Loading a daemon parks abandoned switches. Inspect the raw file
        // and live ledger so that restart recovery cannot mask a stale edit.
        let stored = crate::state::load_snapshot(&dir.path().join("pool.json")).unwrap();
        let ledger = state.ledger().read().await;
        for row in [
            ledger.get_account(&target).unwrap(),
            stored.accounts.iter().find(|row| row.id == target).unwrap(),
        ] {
            let meta = slot_meta(row);
            assert_eq!(meta.state, ExclusiveSlotState::Parked);
            assert!(meta.last_switch_error.is_none());
            assert_eq!(row.readiness, AccountReadiness::Ready);
            if replace {
                assert_eq!(meta.email.as_deref(), Some("new@example.com"));
            } else {
                assert_eq!(row.config_dir.as_deref(), Some("edited-profile"));
                assert_eq!(meta.email.as_deref(), Some("two@example.com"));
            }
        }
    }

    #[tokio::test]
    async fn switches_exclusive_slot_parks_previous_and_refuses_while_leased() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (state, a, b) = switch_fixture(tmp.path()).await;
        use_local_pin(&state, &a).await;
        // While a lease holds the active slot, switching is refused safely.
        let lease = state
            .acquire_lease(AcquireLeaseRequest {
                session_id: SessionId("sess-1".into()),
                host_id: HostId("local".into()),
                provider: ProviderKind::Antigravity,
                tier: ModelTier::Standard,
                ttl_secs: 300,
                exclude_accounts: vec![],
                has_queued_images: false,
                allow_model_fallback: true,
                allow_cross_provider: false,
            })
            .await
            .expect("acquire")
            .expect("lease");

        // The listener's local origin, not the placement string, has to
        // survive both renewal and a daemon restart.
        assert!(state.renew_lease(lease.token, 600).await.unwrap());
        let state = DaemonState::load_for_host(
            Default::default(),
            Some(tmp.path().join("pool.json")),
            None,
            state.host_id().clone(),
        )
        .unwrap();
        let driver = Arc::new(FakeDriver::default());
        let observe = Arc::new(confirmed);
        let blocked = state
            .switch_exclusive_slot_with(
                &b,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                observe.clone(),
            )
            .await
            .expect("switch call");
        assert!(!blocked.switched);
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);

        // Once the lease releases, switching succeeds and parks the previous harness.
        state.release_lease(lease.token).await.expect("release");
        let ok = state
            .switch_exclusive_slot_with(
                &b,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                observe,
            )
            .await
            .expect("switch call");
        assert!(
            ok.switched,
            "expected switch to succeed, got: {:?}",
            ok.reason
        );
        assert_eq!(ok.previous_account_id, Some(a.clone()));
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 1);
        assert_eq!(driver.sign_ins.load(Ordering::Relaxed), 1);

        let snap = state.snapshot().await;
        let rec_a = snap.accounts.iter().find(|r| r.id == a).unwrap();
        let rec_b = snap.accounts.iter().find(|r| r.id == b).unwrap();
        assert_eq!(
            ExclusiveSlotMeta::from_record(rec_a).unwrap().state,
            ExclusiveSlotState::Parked
        );
        assert_eq!(
            ExclusiveSlotMeta::from_record(rec_b).unwrap().state,
            ExclusiveSlotState::Active
        );
    }

    #[tokio::test]
    async fn health_report_and_pool_horizon_reflect_recorded_signals() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let state = DaemonState::new(
            vapor_core::RoutingPolicy::default(),
            Some(tmp.path().join("pool.json")),
            None,
        );
        let host = state.host_id().clone();
        let a = make_agy(
            "antigravity:one",
            "one@example.com",
            &host,
            ExclusiveSlotState::Active,
            90,
        );
        state.upsert_account(a.clone()).await.expect("upsert a");

        let summary = state
            .record_harness_health_signal(
                &a.id,
                RecordHealthSignalRequest {
                    kind: HarnessHealthEventKind::LatencyMs,
                    value: 1_500,
                    recorded_at_secs: None,
                },
            )
            .await
            .expect("record")
            .expect("summary");
        assert_eq!(summary.ttft_p50_ms, Some(1_500));

        let report = state
            .health_comparison_report(Some(ProviderKind::Antigravity))
            .await;
        assert_eq!(report.harnesses.len(), 1);
        assert_eq!(report.harnesses[0].ttft_p50_ms, Some(1_500));
        assert_eq!(
            report.pool_horizon.pressure,
            vapor_proto::FuelPressureBand::ProtectedReserve
        );
        assert!(!report.pool_horizon.missions_admitted);
    }
}
