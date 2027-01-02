// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Daemon-side coordination for host-exclusive login slots (such as Antigravity) and
//! per-harness health telemetry.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use vapor_core::PoolLedger;
use vapor_core::exclusive_slot::{SlotSwitchPlan, plan_local_slot_switch, slot_on_hold};
use vapor_core::health::{LONG_HEALTH_WINDOW_SECS, summarize_harness_health};
use vapor_core::ranking::operator_hold;
use vapor_events::Trust;
use vapor_notify::{
    AnswerPath, Content, How, Need, Origin, Reason, Refs, Request, RequestAction, Urgency,
};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, EXCLUSIVE_SLOT_FACET, ExclusiveSlotMeta,
    ExclusiveSlotState, HarnessHealthEvent, HarnessHealthEventKind, HarnessHealthSummary,
    HealthComparisonReport, PoolEvent, ProviderConcurrency, ProviderKind, SwitchSlotResponse,
};
use vapor_providers::agy_login::{
    AgySlotAuthDriver, SlotAuthDriver, SlotSwitchTarget, SwitchFailure,
};
use vapor_providers::browser::{BrowserTransport, HttpBrowserClient};
use vapor_providers::claude_reset::{resolve_browser_token, resolve_browser_url};
use vapor_providers::onboarding::{Addition, prepare_add};
use vapor_store::locks::Mutex as StdMutex;
use vapor_store::notifications::{Step, Write, fresh_id};

use crate::agy_login::SignInStamp;
use crate::home::needs::SignIn;
use crate::state::DaemonState;

/// Key prefix for exclusive-slot sign-in notifications.
pub(crate) const KEY_PREFIX: &str = "agy-slot-switch:";
pub(crate) const UNMATCHED_LOGIN: &str = "another Google account is signed in";
/// Cooldown before retrying an automatic slot switch for a harness that failed.
const AUTO_SWITCH_RETRY_SECS: u64 = 15 * 60;

/// In-memory coordination state for host-exclusive login slot switches.
#[derive(Default)]
pub(crate) struct SlotSwitchNotes {
    switching: StdMutex<BTreeSet<ProviderKind>>,
    // A failed read or a cache invalidation cannot authorize a sign-out.
    unmatched: StdMutex<Option<Unmatched>>,
    failed: StdMutex<BTreeMap<AccountId, (u64, String)>>,
    /// The automatic switches that a unit test would have started.
    #[cfg(test)]
    planned: StdMutex<Vec<AccountId>>,
}

#[derive(Clone)]
struct Unmatched {
    address: String,
    stamp: Option<SignInStamp>,
    observed_at: u64,
}

fn lock<T>(m: &StdMutex<T>) -> vapor_store::locks::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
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

// A sign-in alone cannot lift a provider block or a permanent hold.
// The ledger can record the observation underneath a timed hold.
pub(crate) fn sign_in_changes_readiness(row: &AccountRecord) -> bool {
    !matches!(row.readiness, AccountReadiness::Held { .. })
        && !vapor_providers::interrupted::account_held(row)
}

fn observe_login(
    ledger: &mut PoolLedger,
    row: AccountRecord,
    readiness: AccountReadiness,
) -> AccountRecord {
    if !sign_in_changes_readiness(&row) {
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
        && !row.has_agy_profile()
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

pub(crate) fn slot_meta(row: &AccountRecord) -> ExclusiveSlotMeta {
    ExclusiveSlotMeta::from_record(row).unwrap_or_else(|| ExclusiveSlotMeta {
        state: ExclusiveSlotState::Parked,
        email: None,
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

pub(crate) fn notify_switch_needed(state: &DaemonState, id: &AccountId, label: &str, reason: &str) {
    let Ok(db) = state.vapor_store() else {
        return;
    };
    let title = format!("Sign in required to switch Antigravity to {label}");
    let body = format!(
        "{reason} Run `vapor harness switch {}` to sign in through Vapor Browser.",
        id.0
    );
    let content = Content {
        need: Need::Auth,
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

/// The person asked for the switch in the queue, so it may bring the browser forward. Its item
/// goes away with the switch, and says why one failed.
pub(crate) fn switch_now(state: &DaemonState, id: &AccountId) {
    if lock(&state.slot_switches().switching).contains(&ProviderKind::Antigravity) {
        return;
    }
    let (state, id) = (state.clone(), id.clone());
    crate::spawn_background(async move {
        let reason = match state.switch_exclusive_slot(&id, true).await {
            Ok(done) => done.reason.filter(|_| !done.switched),
            Err(error) => Some(format!("Vapor couldn't save the switch: {error}.")),
        };
        let ledger = state.ledger().read().await;
        if let (Some(reason), Some(login)) = (reason, ledger.get_account(&id))
            && SignIn::has_request(&state, &notify_key(&id))
        {
            notify_switch_needed(&state, &id, &login.label, &reason);
        }
    });
}

pub(crate) fn clear_switch_notification(state: &DaemonState, id: &AccountId) {
    SignIn::forget(state, &notify_key(id));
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

impl DaemonState {
    pub(crate) fn note_unmatched_login(&self, address: Option<&str>, stamp: Option<SignInStamp>) {
        *lock(&self.slot_switches().unmatched) = address.map(|email| Unmatched {
            address: email.trim().to_owned(),
            stamp,
            observed_at: Self::now_secs(),
        });
    }

    pub(crate) fn has_unmatched_login(&self) -> bool {
        lock(&self.slot_switches().unmatched).is_some()
    }

    /// Only the screen's copy of the local login details may name the account.
    pub(crate) fn login_trouble(&self, rows: &[AccountRecord]) -> BTreeMap<AccountId, String> {
        let mut trouble = self.usage_trouble().all();
        // A switch can settle the mismatch before the next usage pass.
        trouble.retain(|_, why| why.as_str() != UNMATCHED_LOGIN);
        let Some(Unmatched { address, .. }) = lock(&self.slot_switches().unmatched).clone() else {
            return trouble;
        };
        if !self.switching_antigravity()
            && let Some(active) = crate::probe::antigravity_meter_owner(rows.iter())
            && let Some(email) = crate::agy_login::registered(active)
            && !email.eq_ignore_ascii_case(&address)
        {
            let known = crate::agy_login::registrations(rows.iter(), self.host_id(), &address)
                .next()
                .is_some();
            let action = if known {
                "Choose which login to use."
            } else {
                "Add it, or sign in to this login again."
            };
            trouble.insert(
                active.id.clone(),
                format!("Antigravity is signed in to {address}. {action}"),
            );
        }
        trouble
    }

    pub(crate) fn switching_antigravity(&self) -> bool {
        lock(&self.slot_switches().switching).contains(&ProviderKind::Antigravity)
    }

    /// Called under the enrollment lock. For the shared folder, match
    /// registrations before the ordinary folder check.
    pub(crate) async fn prepare_login(
        &self,
        ledger: &mut PoolLedger,
        account: &mut AccountRecord,
        allocate: bool,
        claude: Option<&vapor_proto::ClaudeAdd>,
    ) -> io::Result<(Addition, bool)> {
        use crate::agy_login::{activate, registered, registrations};

        let ordinary = |ledger: &mut PoolLedger, row: &mut AccountRecord| {
            let addition = if allocate {
                prepare_add(
                    ledger,
                    row,
                    Some(self.host_id()),
                    self.clients_home().as_deref(),
                    claude,
                )?
            } else {
                Addition::New { promoted: None }
            };
            Ok((addition, true))
        };
        if !self.shared_login(account)
            || self.switching_antigravity()
            || (!allocate && ledger.get_account(&account.id).is_some())
        {
            return ordinary(ledger, account);
        }
        let active = vapor_providers::antigravity::local_owner(
            ledger.accounts(),
            Some(self.host_id()),
            &crate::state::local_hostname(),
        );
        let (Some(address), Some(active)) = (
            registered(account),
            active.filter(|row| registered(row).is_some()),
        ) else {
            return ordinary(ledger, account);
        };
        if allocate && registered(active).is_some_and(|email| email.eq_ignore_ascii_case(&address))
        {
            return Ok((Addition::Existing(active.clone()), false));
        }
        let previous = active.id.clone();
        let existing = {
            let mut found = registrations(ledger.accounts(), self.host_id(), &address);
            let first = found.next().cloned();
            if found.next().is_some() {
                return Err(io::Error::other(
                    "Several Antigravity logins use this address. Choose which login to use.",
                ));
            }
            first
        };
        let pending = lock(&self.slot_switches().unmatched).clone();
        let confirmed = pending.filter(|login| {
            login.address.eq_ignore_ascii_case(&address)
                && login.stamp == SignInStamp::read(&self.effective_home_dir())
        });
        // An explicit ID is an edit by name. Never redirect it to another ID.
        if !allocate && (existing.is_some() || confirmed.is_none()) {
            return ordinary(ledger, account);
        }
        let Some(login) = confirmed else {
            if let Some(saved) = existing {
                return Ok((Addition::Existing(saved), false));
            }
            account.config_dir = None;
            return ordinary(ledger, account);
        };

        let cache = self.invalidate_native_login().await;
        let added = existing.is_none();
        if let Some(saved) = existing {
            *account = saved;
        } else {
            // Allocate an ID without mistaking the shared folder for a duplicate.
            if allocate {
                let folder = account.config_dir.take();
                prepare_add(ledger, account, Some(self.host_id()), None, None)?;
                account.config_dir = folder;
            }
            ledger.upsert_account(account.clone());
        }
        activate(
            ledger,
            &account.id,
            std::slice::from_ref(&previous),
            &cache,
            login.observed_at,
            Self::now_secs(),
        );
        *account = ledger.get_account(&account.id).unwrap().clone();
        let promoted = ledger.get_account(&previous).cloned();
        Ok((Addition::New { promoted }, added))
    }

    /// The write succeeded. A failed save must leave the warning in place.
    pub(crate) fn slot_added(&self, previous: &AccountRecord, stored: &AccountRecord) {
        if slot_meta(previous).state != ExclusiveSlotState::Parked {
            return;
        }
        let mut pending = lock(&self.slot_switches().unmatched);
        if let Some(login) = pending.as_ref()
            && crate::agy_login::registered(stored)
                .is_some_and(|email| email.eq_ignore_ascii_case(&login.address))
        {
            *pending = None;
        }
        drop(pending);
        self.record_outside_sign_in(&previous.id, &stored.id);
    }

    /// Only after the pool has accepted both rows. A display name, status
    /// line, or registration could contain the person's address.
    pub(crate) fn record_outside_sign_in(&self, from: &AccountId, to: &AccountId) {
        use crate::probe::log_id;
        let Some((subject, refs)) = vapor_events::map::harness_target(log_id(to)) else {
            return;
        };
        let draft = vapor_events::Draft {
            event_type: "harness.signed_in",
            subject,
            refs,
            time: None,
            data: serde_json::json!({
                "by": "person",
                "outside_vapor": true,
                "provider": ProviderKind::Antigravity.as_str(),
                "from_harness": log_id(from),
                "to_harness": log_id(to),
            }),
        };
        crate::events_v2::append_drafts(
            self,
            vec![draft],
            vapor_events::Origin::INTERNAL,
            Some(&self.event_log().deadline()),
            None,
        );
        self.usage_notes().read_changes_again();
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

    /// Builds a side-by-side health comparison report across all enrolled harnesses.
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
        HealthComparisonReport {
            generated_at_secs: now,
            harnesses,
        }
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

    /// Moves this host to a parked login with room. A switch signs the active login out first,
    /// so it needs a new reading of that login (`read`), unless nobody is signed in: a switch
    /// that failed leaves nobody, and a signed-out client reads nothing.
    pub(crate) async fn maybe_auto_switch_exclusive_slot(&self, now_secs: u64, read: bool) {
        if self.allow_subscriptions().is_err()
            || !crate::settings::is_on(self, vapor_proto::settings::Setting::SwitchLogins)
            || !read && self.maybe_signed_in().await
        {
            return;
        }
        if let SlotSwitchPlan::SwitchTo { to, .. } = self.antigravity_plan(now_secs).await {
            // Unit tests use a stand-in driver and never start the browser.
            #[cfg(test)]
            lock(&self.slot_switches().planned).push(to);
            #[cfg(not(test))]
            {
                let state = self.clone();
                crate::spawn_background(async move {
                    let _ = state.switch_exclusive_slot(&to, false).await;
                });
            }
        }
    }

    fn shared_login(&self, row: &AccountRecord) -> bool {
        row.provider == ProviderKind::Antigravity
            && !row.has_agy_profile()
            && crate::trail::local_enrollment(row, self.host_id())
    }

    async fn maybe_signed_in(&self) -> bool {
        self.ledger().read().await.accounts().any(|row| {
            self.shared_login(row)
                && row.readiness != AccountReadiness::SignedOut
                && ExclusiveSlotMeta::from_record(row)
                    .is_none_or(|slot| slot.state != ExclusiveSlotState::Parked)
        })
    }

    async fn antigravity_plan(&self, now_secs: u64) -> SlotSwitchPlan {
        let excluded: Vec<AccountId> = lock(&self.slot_switches().failed)
            .iter()
            .filter(|(_, (failed_at, _))| {
                now_secs.saturating_sub(*failed_at) < AUTO_SWITCH_RETRY_SECS
            })
            .map(|(id, _)| id.clone())
            .collect();
        let ledger = self.ledger().read().await;
        let local: Vec<_> = ledger
            .accounts_at(now_secs)
            .filter(|row| self.shared_login(row))
            .collect();
        let live = self.slot_leases(&ledger, ProviderKind::Antigravity, now_secs);
        plan_local_slot_switch(&local, live, now_secs, &excluded)
    }

    // A local wrapper can use a hostname or "local" for placement. Read
    // the listener's record under the ledger lock so renewal cannot race it.
    fn slot_leases(&self, ledger: &PoolLedger, provider: ProviderKind, now: u64) -> u32 {
        ledger
            .leases()
            .filter(|lease| {
                lease.provider == provider
                    && lease.expires_at_secs > now
                    && (lease.host_id == *self.host_id() || self.local_leases().includes(lease))
                    && !ledger
                        .get_account(&lease.account_id)
                        .is_some_and(AccountRecord::has_agy_profile)
            })
            .count() as u32
    }

    // Called with the ledger write lock. A full enrollment can carry an
    // old Switching marker or infer Active while both logins are Switching.
    // Keep the new identity, but only the verified switch may activate it.
    pub(crate) fn park_during_switch(&self, row: &mut AccountRecord) -> bool {
        if !self.shared_login(row) || !lock(&self.slot_switches().switching).contains(&row.provider)
        {
            return false;
        }
        let mut meta = slot_meta(row);
        meta.state = ExclusiveSlotState::Parked;
        meta.apply_to_record(row);
        true
    }

    /// Switches this host's login to `target_id`, using Vapor Browser only if sign-in is needed.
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
        self.subscription_access()?;
        // Settings can change while the planned switch waits or the client answers.
        let disabled = || {
            self.allow_subscriptions().is_err()
                || (!interactive
                    && !crate::settings::is_on(self, vapor_proto::settings::Setting::SwitchLogins))
        };
        let refused = |reason: &str| {
            Ok(SwitchSlotResponse {
                account_id: target_id.clone(),
                provider: ProviderKind::Antigravity,
                switched: false,
                previous_account_id: None,
                email: None,
                reason: Some(reason.into()),
            })
        };
        let off = "Automatic login switches are off.";
        if disabled() {
            return refused(off);
        }
        let ledger = self.ledger().read().await;
        let Some(target) = ledger.get_account(target_id).cloned() else {
            return refused(&format!("Harness `{}` is not registered.", target_id.0));
        };

        if target.has_agy_profile() {
            return refused("This login has its own folder. Choose it when you start a session.");
        }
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
            return refused("This harness is pinned to a different host.");
        }

        if let AccountReadiness::Limited {
            reason,
            resets_at_secs: None,
        } = vapor_core::lease::provider_readiness(&target).as_ref()
            && vapor_providers::interrupted::provider_hold(target.provider, reason)
        {
            return refused(reason);
        }

        let Some(expected_email) =
            crate::agy_login::registered(&target).map(|s| s.to_ascii_lowercase())
        else {
            return refused(
                "Register the harness's email (`vapor harness add ... --email <email>`) before switching.",
            );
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

        // A native status check can take seconds. Keep the switch guard,
        // but let sessions renew leases and people change holds meanwhile.
        let revision = ledger.account_revision(target_id);
        let cache = self.invalidate_native_login().await;
        drop(ledger);
        let home = self.effective_home_dir();
        let ask = async || {
            let stamp = SignInStamp::read(&home);
            let found = observe_email()
                .await
                .map(|email| email.trim().to_ascii_lowercase())
                .filter(|email| !email.is_empty());
            (stamp, found)
        };
        let (mut stamp, mut found) = ask().await;
        // The client also writes this file when it renews its own sign-in, once an hour.
        if SignInStamp::read(&home) != stamp {
            (stamp, found) = ask().await;
        }
        if disabled() {
            return refused(off);
        }
        let observed_at = Self::now_secs();
        let (writer, mut ledger) = self.lock_native_login(found.is_some()).await;
        let now = Self::now_secs();
        let changed_login = "The login changed while Antigravity checked the account. Try again.";
        if ledger.account_revision(target_id) != revision || SignInStamp::read(&home) != stamp {
            return refused(changed_login);
        }
        let target_row = ledger
            .accounts_at(now)
            .find(|row| row.id == *target_id)
            .unwrap();
        let local = || ledger.accounts().filter(|acc| self.shared_login(acc));
        let previous =
            vapor_providers::antigravity::native_owner(local()).filter(|prev| prev.id != target.id);
        let previous_id = previous.map(|prev| prev.id.clone());
        let other_owners = |than: &AccountId| {
            let than = than.clone();
            local().filter(move |row| {
                row.id != than
                    && ExclusiveSlotMeta::from_record(row)
                        .is_none_or(|m| m.state != ExclusiveSlotState::Parked)
            })
        };
        let already_signed_in = if found.as_ref() == Some(&expected_email) {
            Some(target_row.clone())
        } else if let Some(email) = found.as_deref()
            && !interactive
            && slot_meta(&target_row).state == ExclusiveSlotState::Parked
            && other_owners(target_id).next().is_none()
        {
            // A switch that failed leaves the slot to nobody. A person who then signed in to
            // another login keeps it.
            let mut known = crate::agy_login::registrations(local(), self.host_id(), email);
            known.next().cloned().filter(|_| known.next().is_none())
        } else {
            None
        };
        if let Some(target) = already_signed_in {
            // This changes no client process. Its live leases stay on their
            // original registrations, even when the person changed accounts.
            let email = found.unwrap_or(expected_email);
            let outside = previous
                .and_then(crate::agy_login::registered)
                .is_some_and(|other| !other.eq_ignore_ascii_case(&email));
            let mut ids: Vec<_> = other_owners(&target.id).map(|row| row.id.clone()).collect();
            let mut next = writer.as_ref().map(|_| ledger.clone());
            let pool = next.as_mut().unwrap_or(&mut ledger);
            crate::agy_login::activate(pool, &target.id, &ids, &cache, observed_at, now);
            ids.push(target.id.clone());
            let rows: Vec<_> = ids
                .iter()
                .map(|id| pool.get_account(id).unwrap().clone())
                .collect();
            if let (Some(writer), Some(next)) = (writer, next) {
                self.save_native_login(writer, ledger, next).await?;
            } else {
                drop(ledger);
            }
            if outside && let Some(from) = &previous_id {
                self.record_outside_sign_in(from, &target.id);
            }
            return Ok(self.switched(target, previous_id, email, rows));
        }
        drop(writer);

        if let Some(address) = found.as_deref() {
            let changed = previous
                .and_then(crate::agy_login::registered)
                .is_none_or(|email| !email.eq_ignore_ascii_case(address));
            self.note_unmatched_login(changed.then_some(address), stamp);
        }
        // Only a change at the client needs permission to sign out.
        if operator_hold(&target_row.readiness) {
            return refused("Unhold this harness before switching to it.");
        }

        if !interactive && self.has_unmatched_login() {
            return Ok(SwitchSlotResponse {
                account_id: target.id,
                provider: target.provider,
                switched: false,
                previous_account_id: previous_id,
                email: Some(expected_email),
                reason: Some(
                    "The active Antigravity account changed. Check the login before switching."
                        .into(),
                ),
            });
        }
        let browser_profile = ExclusiveSlotMeta::browser_profile_for(&target);
        // Register under the ledger lock so removal reaches even the first browser call.
        let Some(sign_in) = SignIn::begin(self, notify_key(target_id)) else {
            return refused("Another sign-in for this login is running.");
        };

        let target_was_active = slot_meta(&target).state == ExclusiveSlotState::Active;
        let marked_rows = {
            let live_leases = self.slot_leases(&ledger, target.provider, now);
            // The hold can arrive after the planner queued this switch.
            if !interactive
                && let Some(owner) = previous
                && slot_on_hold(owner, now)
            {
                return Ok(SwitchSlotResponse {
                    account_id: target.id,
                    provider: target.provider,
                    switched: false,
                    previous_account_id: Some(owner.id.clone()),
                    email: Some(expected_email),
                    reason: Some("The active Antigravity login is paused. Open it in Usage and choose Resume.".into()),
                });
            }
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
            // An ambiguous owner does not mean the slot is empty. Multiple
            // active registrations and older imports can all name this login.
            let marked: Vec<_> = other_owners(target_id)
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
            marked
        };
        drop(ledger);
        let undo_marks = async || {
            let mut ledger = self.ledger().write().await;
            let mut restored = Vec::new();
            for (marked, original) in &marked_rows {
                if let Some(mut row) = switching_row(&ledger, marked) {
                    restore_slot(&mut row, original.as_ref());
                    ledger.upsert_account(row.clone());
                    restored.push(row);
                }
            }
            restored
        };
        if let Err(error) = self.persist().await {
            undo_marks().await;
            return Err(error);
        }
        for (row, _) in &marked_rows {
            self.emit_event(PoolEvent::AccountUpdated(row.clone()));
        }

        let label = target.label.clone();
        let expected_for_worker = expected_email.clone();
        let profile_for_worker = browser_profile.clone();
        let state_for_cancel = self.clone();
        let login = target.id.clone();
        let waiting = sign_in.clone();

        // Run browser preflight BEFORE signing out the working login. Track whether
        // sign_out already ran so a post-sign-out failure never leaves `previous` marked Active.
        enum Attempt {
            LoginChanged,
            SignedIn,
        }
        let switch_outcome = crate::blocking::run(move || {
            let browser = browser_factory();
            let cancelled = || state_for_cancel.event_log().is_closing() || waiting.cancelled();
            let req = SlotSwitchTarget {
                browser_profile: &profile_for_worker,
                label: &label,
                email: &expected_for_worker,
                interactive,
                again: &|| waiting.again(),
                cancelled: &cancelled,
            };
            if let Err(failure) = driver.preflight(browser.as_ref(), &req) {
                return Err((failure, false));
            }
            // The person may have signed in while the browser was opening.
            if cancelled() || SignInStamp::read(&home) != stamp {
                return Ok(Attempt::LoginChanged);
            }
            if let Err(err) = driver.sign_out(&home) {
                return Err((SwitchFailure::new(err), true));
            }
            if cancelled() {
                return Err((SwitchFailure::new("The sign-in stopped."), true));
            }
            let mut progress = |page| {
                if interactive {
                    waiting.show(page, || {
                        notify_switch_needed(
                            &state_for_cancel,
                            &login,
                            &label,
                            "Sign in to Google in Vapor Browser.",
                        );
                    });
                }
            };
            driver
                .sign_in(browser.as_ref(), &home, &req, &mut progress)
                .map_err(|failure| {
                    let failure = if waiting.cancelled() {
                        SwitchFailure::new("You cancelled the sign-in.")
                    } else {
                        failure
                    };
                    (failure, true)
                })?;
            Ok(Attempt::SignedIn)
        })
        .await
        .map_err(|err| format!("slot switch worker failed: {err}"));
        sign_in.closed();

        let failure_and_signed_out = match switch_outcome {
            Ok(Ok(Attempt::LoginChanged)) => {
                let restored = undo_marks().await;
                self.persist().await?;
                for row in restored {
                    self.emit_event(PoolEvent::AccountUpdated(row));
                }
                return refused(changed_login);
            }
            Ok(Ok(Attempt::SignedIn)) => match (observe_email)().await {
                Some(found) if found.trim().eq_ignore_ascii_case(&expected_email) => None,
                // The reason goes to `pool.json` too, so it can't name the account.
                Some(_) => Some((
                    SwitchFailure::new(
                        "Antigravity signed in to another Google account instead of this login's.",
                    ),
                    true,
                )),
                None => Some((
                    SwitchFailure::new(
                        "Antigravity did not report an active sign-in after switching.",
                    ),
                    true,
                )),
            },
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
                // An unknown account that was signed in before is gone now.
                self.note_unmatched_login(None, None);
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
            let asked = interactive && SignIn::has_request(self, &notify_key(&target.id));
            if !enrollment_changed && (asked || !interactive && failure.sign_in) {
                sign_in.if_current(|| {
                    notify_switch_needed(self, &target.id, &target.label, &failure.reason);
                });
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
            let peers: Vec<AccountRecord> = ledger
                .accounts()
                .filter(|acc| self.shared_login(acc))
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
        self.persist().await?;
        Ok(self.switched(target, previous_id, expected_email, updated_rows))
    }

    fn switched(
        &self,
        target: AccountRecord,
        previous_account_id: Option<AccountId>,
        email: String,
        rows: Vec<AccountRecord>,
    ) -> SwitchSlotResponse {
        self.note_unmatched_login(None, None);
        lock(&self.slot_switches().failed).remove(&target.id);
        clear_switch_notification(self, &target.id);
        for row in rows {
            self.emit_event(PoolEvent::AccountUpdated(row));
        }
        SwitchSlotResponse {
            account_id: target.id,
            provider: target.provider,
            switched: true,
            previous_account_id,
            email: Some(email),
            reason: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vapor_core::exclusive_slot::plan_slot_switch;
    use vapor_proto::{
        AcquireLeaseRequest, BasisPoints, HostId, ModelTier, QuotaWindow, SessionId, UsageSnapshot,
    };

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
            .with_home_dir(dir.to_owned())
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

    fn private_agy(host: &HostId) -> AccountRecord {
        let email = "separate@example.org";
        let mut private = make_agy("agy:private", email, host, ExclusiveSlotState::Parked, 10);
        private.config_dir = Some("/example/private/.gemini/antigravity-cli".into());
        private.facets.insert(
            vapor_proto::AGY_PROFILE.into(),
            serde_json::json!({
                "email": email, "version": "1.6.7"
            }),
        );
        private
    }

    // [usage.actions]
    #[tokio::test]
    async fn private_agy_release_cannot_trigger_a_shared_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let (state, first, second) = switch_fixture(dir.path()).await;
        let private = private_agy(state.host_id());
        let now = DaemonState::now_secs();
        {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(private.clone());
            let full = AccountReadiness::Limited {
                resets_at_secs: Some(now + 3_600),
                reason: "limit".into(),
            };
            ledger.set_account_readiness(&first, full).unwrap();
        }
        let mut request = AcquireLeaseRequest {
            session_id: SessionId("private".into()),
            host_id: HostId("local".into()),
            provider: ProviderKind::Antigravity,
            tier: ModelTier::Standard,
            ttl_secs: 600,
            exclude_accounts: vec![],
            has_queued_images: false,
            allow_model_fallback: false,
            allow_cross_provider: false,
        };
        let lease = state.acquire_lease(request.clone()).await.unwrap().unwrap();
        assert_eq!(lease.account_id, private.id);
        assert!(matches!(state.antigravity_plan(now).await,
            SlotSwitchPlan::SwitchTo { to, .. } if to == second));
        assert!(state.release_lease(lease.token).await.unwrap());
        assert!(lock(&state.slot_switches().planned).is_empty());

        // Ending a session on the full shared login does let the standby take over.
        request.session_id = SessionId("shared".into());
        request.exclude_accounts.push(private.id);
        let shared = state
            .acquire_at_limit(request, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shared.account_id, first);
        assert!(state.release_lease(shared.token).await.unwrap());
        assert_eq!(*lock(&state.slot_switches().planned), [second]);
        state.ledger().read().await.verify_invariants().unwrap();
    }

    // [usage.actions]
    #[tokio::test]
    async fn private_agy_sessions_do_not_hold_or_move_with_the_shared_login() {
        use vapor_proto::{Lease, LeaseToken};

        let dir = tempfile::tempdir().unwrap();
        let (state, first, second) = switch_fixture(dir.path()).await;
        let private = private_agy(state.host_id());
        let id = private.id.clone();
        let now = DaemonState::now_secs();
        let lease = Lease {
            token: LeaseToken(1),
            session_id: SessionId("active".into()),
            host_id: state.host_id().clone(),
            account_id: id.clone(),
            provider: private.provider,
            tier: ModelTier::Standard,
            acquired_at_secs: now,
            expires_at_secs: now + 600,
        };
        let before = {
            let mut ledger = state.ledger().write().await;
            ledger.upsert_account(private);
            ledger.restore_leases(vec![lease.clone()], now);
            ledger.get_account(&id).unwrap().clone()
        };
        let driver = Arc::new(FakeDriver::default());
        let refused = state
            .switch_exclusive_slot_with(
                &id,
                true,
                driver.clone(),
                || panic!("private sign-in opened the browser"),
                Arc::new(|| -> Email { panic!("checked the shared login") }),
            )
            .await
            .unwrap();
        assert!(!refused.switched);
        let changed = state
            .switch_exclusive_slot_with(
                &second,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                after_sign_in(confirmed),
            )
            .await
            .unwrap();
        assert!(changed.switched, "{:?}", changed.reason);
        assert_eq!(changed.previous_account_id, Some(first));
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 1);
        let ledger = state.ledger().read().await;
        assert_eq!(ledger.get_account(&id), Some(&before));
        assert_eq!(ledger.leases().collect::<Vec<_>>(), [&lease]);
        ledger.verify_invariants().unwrap();
    }

    // Give every answer a distinct time so two readings with the same quota
    // can still be traced back to the client's status at that step.
    fn read_slot(ledger: &mut PoolLedger, host: &HostId, email: Option<&str>, at: u64) {
        use crate::agy_login::{CachedLogin, Check, LoginCache, assign_meter};
        let rows: Vec<_> = ledger.accounts().cloned().collect();
        let active = crate::probe::antigravity_meter_owner(rows.iter()).unwrap();
        let login =
            email.map(|email| serde_json::from_value(serde_json::json!({"email": email})).unwrap());
        let reading = CachedLogin::new(active, login, None);
        // Each pass starts without cached status, as after a restart.
        let cache = LoginCache::default();
        let check = Check::new(&rows, host, active, cache.generation, reading);
        let mut account = active.clone();
        account.usage = Some(UsageSnapshot {
            observed_at_secs: at,
            ..Default::default()
        });
        let mut meters = vec![crate::probe::Observation {
            account,
            catalog: None,
            model_usage: None,
            native: true,
            identity: None,
            anonymous_agy: false,
            subscription: None,
            codex_plan: None,
            renewed: false,
            login: None,
            summary_windows: None,
            codex_included: false,
            payer: None,
            banked: None,
        }];
        if let Some(check) = &check {
            assert!(check.current(ledger, host, &ledger.account_revisions(), &cache));
            check.apply(ledger, &cache, DaemonState::now_secs());
        }
        assign_meter(check.as_ref(), ledger, &mut meters);
        for meter in meters {
            ledger
                .update_account_usage(&meter.account.id, meter.account.usage.unwrap())
                .unwrap();
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum SlotAction {
        Outside(&'static str),
        Read,
        NoAddress,
        Switch(usize),
    }

    const LOGINS: [(&str, &str); 2] = [
        ("antigravity:one", "one@example.com"),
        ("antigravity:two", "two@example.com"),
    ];

    async fn replay_slot(actions: &[SlotAction]) {
        use ExclusiveSlotState::{Active, Parked};
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.path().to_owned())
            .with_host_id(HostId("test-installation".into()));
        let mut client = LOGINS[0].1;
        let mut active = client;
        let mut reports = Vec::new();
        for (id, email) in LOGINS {
            let slot = if email == active { Active } else { Parked };
            let mut row = make_agy(id, email, state.host_id(), slot, 0);
            row.usage = None;
            state.ledger().write().await.upsert_account(row);
        }
        for &action in actions {
            match action {
                SlotAction::Outside(email) => client = email,
                SlotAction::Read | SlotAction::NoAddress => {
                    let address = matches!(action, SlotAction::Read).then_some(client);
                    reports.push(address);
                    let mut ledger = state.ledger().write().await;
                    read_slot(&mut ledger, state.host_id(), address, reports.len() as u64);
                    if address.is_some() && LOGINS.iter().any(|&(_, email)| email == client) {
                        active = client;
                    }
                }
                SlotAction::Switch(index) => {
                    let (id, target) = LOGINS[index];
                    let driver = Arc::new(FakeDriver::default());
                    let observer = driver.clone();
                    let result = state
                        .switch_exclusive_slot_with(
                            &AccountId(id.into()),
                            true,
                            driver.clone(),
                            || Box::new(DummyBrowser::Online),
                            Arc::new(move || {
                                let email = if observer.sign_ins.load(Ordering::Relaxed) == 0 {
                                    client
                                } else {
                                    target
                                };
                                Box::pin(async move { Some(email.to_owned()) }) as Email
                            }),
                        )
                        .await
                        .unwrap();
                    assert!(result.switched, "{:?}", result.reason);
                    let changes = usize::from(client != target);
                    assert_eq!(driver.sign_outs.load(Ordering::Relaxed), changes);
                    assert_eq!(driver.sign_ins.load(Ordering::Relaxed), changes);
                    active = target;
                    client = target;
                }
            }
            let ledger = state.ledger().read().await;
            ledger.verify_invariants().unwrap();
            assert_eq!(ledger.accounts().count(), LOGINS.len());
            for (id, email) in LOGINS {
                let row = ledger.get_account(&AccountId(id.into())).unwrap();
                let slot = slot_meta(row);
                assert_eq!(slot.email.as_deref(), Some(email));
                assert_eq!(slot.state, if email == active { Active } else { Parked });
                let last = reports.iter().rposition(|&address| address == Some(email));
                assert_eq!(
                    row.usage.as_ref().map(|usage| usage.observed_at_secs),
                    last.map(|index| index as u64 + 1),
                    "{id} after {action:?}, reports {reports:?}",
                );
            }
        }
    }

    #[test]
    fn every_order_keeps_one_active_login_and_each_reading_with_its_account() {
        use SlotAction::{NoAddress, Outside, Read, Switch};
        use proptest::test_runner::{Config, RngSeed, TestRunner};
        let action = proptest::sample::select(vec![
            Outside(LOGINS[0].1),
            Outside(LOGINS[1].1),
            Outside("sam@example.com"),
            Read,
            NoAddress,
            Switch(0),
            Switch(1),
        ]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        TestRunner::new(Config {
            cases: 64,
            rng_seed: RngSeed::Fixed(0x51_07),
            failure_persistence: None,
            ..Config::default()
        })
        .run(&proptest::collection::vec(action, 1..=32), |actions| {
            runtime.block_on(replay_slot(&actions));
            Ok(())
        })
        .unwrap();
    }

    // These tests exercise the browser path. The client gives no answer
    // before sign-out, then reports what happened during sign-in.
    fn after_sign_in(verify: impl Fn() -> Email + Send + Sync) -> Arc<impl Fn() -> Email> {
        let calls = AtomicUsize::new(0);
        Arc::new(move || {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                Box::pin(async { None }) as Email
            } else {
                verify()
            }
        })
    }

    struct NoSignIn;

    impl SlotAuthDriver for NoSignIn {
        fn sign_out(&self, _: &std::path::Path) -> Result<(), String> {
            panic!("the requested login is already signed in")
        }

        fn sign_in(
            &self,
            _: &dyn BrowserTransport,
            _: &std::path::Path,
            _: &SlotSwitchTarget<'_>,
            _: &mut dyn FnMut(vapor_providers::agy_login::SwitchProgress),
        ) -> Result<(), SwitchFailure> {
            panic!("the requested login is already signed in")
        }
    }

    fn sign_ins(state: &DaemonState) -> Vec<vapor_events::Event> {
        let filter = vapor_store::EventFilter {
            event_type: Some("harness.signed_in".into()),
            subject: None,
        };
        state
            .vapor_store()
            .unwrap()
            .events_after(&state.host_id().0, 0, 10, &filter)
            .unwrap()
            .events
    }

    fn one_outside_sign_in(state: &DaemonState, from: &AccountId, to: &AccountId) {
        let events = sign_ins(state);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.subject.id(), to.0);
        assert_eq!(event.refs.harness.as_ref(), Some(&to.0));
        assert_eq!(event.data["outside_vapor"], true);
        assert_eq!(event.data["from_harness"], from.0);
        assert_eq!(event.data["to_harness"], to.0);
        assert!(!serde_json::to_string(event).unwrap().contains('@'));
    }

    #[tokio::test]
    async fn an_address_in_a_custom_login_id_stays_out_of_the_sign_in_event() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = switch_fixture(dir.path()).await;
        state.record_outside_sign_in(
            &AccountId("agy:alex@example.com".into()),
            &AccountId("agy:sam@example.com".into()),
        );
        let events = sign_ins(&state);
        assert_eq!(events.len(), 1);
        assert!(!serde_json::to_string(&events).unwrap().contains('@'));
    }

    #[tokio::test]
    async fn a_switch_to_the_account_that_is_signed_in_opens_no_browser() {
        for interactive in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (state, first, second) = switch_fixture(dir.path()).await;
            let mut old = state.account(&first).await.unwrap();
            old.config_dir = Some("shared".into());
            state.ledger().write().await.upsert_account(old);
            let mut events = state.subscribe();
            let result = state
                .switch_exclusive_slot_with(
                    &second,
                    interactive,
                    Arc::new(NoSignIn),
                    || panic!("no browser needed"),
                    Arc::new(|| Box::pin(async { Some(" TWO@example.com ".into()) }) as Email),
                )
                .await
                .unwrap();
            assert!(result.switched, "{:?}", result.reason);
            assert_eq!(result.previous_account_id.as_ref(), Some(&first));
            let saved = crate::state::load_snapshot(&dir.path().join("pool.json")).unwrap();
            assert_eq!(saved.accounts, state.snapshot().await.accounts);
            let old = state.account(&first).await.unwrap();
            assert_eq!(slot_meta(&old).state, ExclusiveSlotState::Parked);
            assert!(old.usage.is_none() && old.config_dir.is_none());
            let new = state.account(&second).await.unwrap();
            assert_eq!(slot_meta(&new).state, ExclusiveSlotState::Active);
            assert_eq!(new.config_dir.as_deref(), Some("shared"));
            let mut changed = BTreeSet::new();
            while let Ok(event) = events.try_recv() {
                if let PoolEvent::AccountUpdated(row) = event {
                    assert_ne!(slot_meta(&row).state, ExclusiveSlotState::Switching);
                    changed.insert(row.id);
                }
            }
            one_outside_sign_in(&state, &first, &second);
            assert_eq!(changed, BTreeSet::from([first, second]));
        }
    }

    fn change_sign_in(marker: &std::path::Path) {
        use std::io::Write;
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        let mut options = std::fs::OpenOptions::new();
        let mut file = options.create(true).append(true).open(marker).unwrap();
        file.write_all(b".").unwrap();
    }

    #[tokio::test]
    async fn a_client_that_renews_its_own_sign_in_does_not_stop_the_switch() {
        let dir = tempfile::tempdir().unwrap();
        let (state, first, second) = switch_fixture(dir.path()).await;
        let marker = dir
            .path()
            .join(".gemini/antigravity-cli/antigravity-oauth-token-unified");
        let driver = Arc::new(FakeDriver::default());
        let asked = AtomicUsize::new(0);
        let signing_in = driver.clone();
        let observe = Arc::new(move || {
            if asked.fetch_add(1, Ordering::Relaxed) == 0 {
                change_sign_in(&marker);
            }
            if signing_in.sign_ins.load(Ordering::Relaxed) == 0 {
                Box::pin(async { Some("one@example.com".into()) }) as Email
            } else {
                confirmed()
            }
        });
        let result = state
            .switch_exclusive_slot_with(
                &second,
                false,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                observe,
            )
            .await
            .unwrap();
        assert!(result.switched, "{:?}", result.reason);
        assert_eq!(result.previous_account_id, Some(first));
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_sign_in_during_preflight_cancels_the_switch_before_sign_out() {
        for during_status in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (state, _, target) = switch_fixture(dir.path()).await;
            let before = state.snapshot().await.accounts;
            let folder = dir.path().join(".gemini/antigravity-cli");
            std::fs::create_dir_all(&folder).unwrap();
            let marker = folder.join("antigravity-oauth-token-unified");
            let driver = Arc::new(FakeDriver::default());
            let observe = {
                let marker = marker.clone();
                Arc::new(move || {
                    if during_status {
                        change_sign_in(&marker);
                        confirmed()
                    } else {
                        Box::pin(async { Some("one@example.com".into()) }) as Email
                    }
                })
            };
            let result = state
                .switch_exclusive_slot_with(
                    &target,
                    false,
                    driver.clone(),
                    move || {
                        assert!(!during_status);
                        std::fs::File::create_new(&marker).unwrap();
                        Box::new(DummyBrowser::Online)
                    },
                    observe,
                )
                .await
                .unwrap();
            assert!(!result.switched);
            assert!(result.reason.unwrap().contains("login changed"));
            assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);
            assert_eq!(driver.sign_ins.load(Ordering::Relaxed), 0);
            assert!(!state.switching_antigravity());
            assert_eq!(state.snapshot().await.accounts, before);
            assert!(lock(&state.slot_switches().failed).is_empty());
            assert!(sign_ins(&state).is_empty());
            if !during_status {
                let disk = crate::state::load_snapshot(&dir.path().join("pool.json")).unwrap();
                assert_eq!(disk.accounts, before);
            }
        }
    }

    #[tokio::test]
    async fn an_address_check_cannot_activate_a_replacement_registration() {
        let dir = tempfile::tempdir().unwrap();
        let (state, first, second) = switch_fixture(dir.path()).await;
        let observe = {
            let state = state.clone();
            let id = second.clone();
            Arc::new(move || {
                assert!(state.switching_antigravity());
                let mut ledger = state
                    .ledger()
                    .try_write()
                    .expect("the client can take seconds");
                ledger.upsert_account(make_agy(
                    &id.0,
                    "sam@example.com",
                    state.host_id(),
                    ExclusiveSlotState::Parked,
                    0,
                ));
                confirmed()
            })
        };
        let result = state
            .switch_exclusive_slot_with(
                &second,
                true,
                Arc::new(NoSignIn),
                || panic!("the login changed"),
                observe,
            )
            .await
            .unwrap();
        assert!(!result.switched);
        assert!(!state.switching_antigravity());
        assert_eq!(
            slot_meta(&state.account(&first).await.unwrap()).state,
            ExclusiveSlotState::Active
        );
        let replacement = slot_meta(&state.account(&second).await.unwrap());
        assert_eq!(replacement.state, ExclusiveSlotState::Parked);
        assert_eq!(replacement.email.as_deref(), Some("sam@example.com"));
    }

    fn signed_in_as(home: &std::path::Path, email: &str) -> std::path::PathBuf {
        // Only the status line names the login. The meter reports an empty week.
        let agy = home.join("agy");
        vapor_test_support::write_ready_script(
            &agy,
            &r#"#!/bin/sh
if [ "$*" = "usage --json" ]; then
  echo '{"buckets":[{"id":"gemini-weekly","remaining_fraction":0.0}]}'
  exit
fi
exec python3 -I -S -c '
import json, os, shlex, sys
assert sys.argv[1] == "--settings"
command = shlex.split(json.loads(sys.argv[2])["statusLine"]["command"])
frame = dict(email=ADDRESS, plan_tier="Pro", quota={"week": {}})
read, write = os.pipe()
os.write(write, json.dumps(frame).encode())
os.close(write)
os.dup2(read, 0)
os.execv(command[0], command)
' "$@"
"#
            .replace("ADDRESS", &serde_json::to_string(email).unwrap()),
            0o700,
        );
        agy
    }

    #[tokio::test]
    async fn replacing_the_sign_in_refreshes_an_imported_login_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let state = DaemonState::new(Default::default(), None, None)
            .with_host_id(HostId("test-installation".into()))
            .with_home_dir(home.to_owned());
        let folder = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        let marker = folder.join("antigravity-oauth-token-unified");
        let mut row = make_agy(
            "antigravity:local",
            "",
            state.host_id(),
            ExclusiveSlotState::Active,
            0,
        );
        row.facets.remove(EXCLUSIVE_SLOT_FACET);
        row.config_dir = Some(folder.to_string_lossy().into_owned());
        state.ledger().write().await.upsert_account(row);

        for email in ["alex@example.com", "sam@example.com"] {
            // Two empty files can have the same length and modification time.
            let replacement = folder.join("empty");
            std::fs::File::create_new(&replacement)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
            std::fs::rename(replacement, &marker).unwrap();
            let shown = state.local_snapshot().await;
            assert!(
                !shown.accounts[0]
                    .facets
                    .contains_key(vapor_proto::NATIVE_LOGIN)
            );
            let agy = signed_in_as(home, email);
            state
                .probe_local_usage_with_home_and_bins(
                    home,
                    agy.to_str().unwrap(),
                    "missing",
                    "missing",
                )
                .await
                .unwrap();
            let shown = state.local_snapshot().await;
            assert_eq!(
                shown.accounts[0].facets[vapor_proto::NATIVE_LOGIN]["email"],
                email
            );
        }
        std::fs::remove_file(marker).unwrap();
        let shown = state.local_snapshot().await;
        assert!(
            !shown.accounts[0]
                .facets
                .contains_key(vapor_proto::NATIVE_LOGIN)
        );
    }

    #[tokio::test]
    async fn a_reading_from_before_the_switch_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, second) = switch_fixture(home).await;
        let before = state.snapshot().await.accounts;
        let revisions = state.ledger().read().await.account_revisions();
        let mut events = state.subscribe();
        let agy = signed_in_as(home, "two@example.com");
        let bin = agy.to_str().unwrap();
        let probe = || state.probe_local_usage_with_home_and_bins(home, bin, "missing", "missing");
        // Stop polling the pass while the switch runs. A refused switch
        // leaves both revisions intact, so only the generation can catch it.
        let mut pending = std::pin::pin!(probe());
        assert!(futures_util::poll!(&mut pending).is_pending());
        let result = state
            .switch_exclusive_slot_with(
                &second,
                false,
                Arc::new(NoSignIn),
                || panic!("the active account changed"),
                Arc::new(|| Box::pin(async { Some("sam@example.com".into()) }) as Email),
            )
            .await
            .unwrap();
        assert!(!result.switched && state.has_unmatched_login());
        assert!(!state.switching_antigravity());
        assert_eq!(pending.await.unwrap().accounts, before);
        assert_eq!(state.local_snapshot().await.accounts, before);
        assert_eq!(state.ledger().read().await.account_revisions(), revisions);
        assert!(state.has_unmatched_login());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));

        assert!(sign_ins(&state).is_empty());
        // The next pass can still confirm the same address and meter.
        probe().await.unwrap();
        assert!(!state.has_unmatched_login());
        let owner = state.account(&second).await.unwrap();
        assert_eq!(slot_meta(&owner).state, ExclusiveSlotState::Active);
        assert_eq!(owner.usage.unwrap().weekly.unwrap().used, BasisPoints::FULL);
    }

    #[tokio::test]
    async fn a_switch_guard_hides_cached_status_and_skips_both_client_commands() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, _) = switch_fixture(home).await;
        let agy = signed_in_as(home, "one@example.com");
        let bin = agy.to_str().unwrap();
        let probe = || state.probe_local_usage_with_home_and_bins(home, bin, "missing", "missing");
        probe().await.unwrap();
        let displays_login = |snapshot: &vapor_proto::PoolSnapshot| {
            snapshot
                .accounts
                .iter()
                .any(|row| row.facets.contains_key(vapor_proto::NATIVE_LOGIN))
        };
        assert!(displays_login(&state.local_snapshot().await));
        let _guard = begin_switch(&state, ProviderKind::Antigravity).unwrap();
        assert!(!displays_login(&state.local_snapshot().await));
        vapor_test_support::write_executable(&agy, "#!/bin/sh\ntouch \"${0%/*}/called\"\n", 0o700);
        probe().await.unwrap();
        assert!(!home.join("called").exists());
    }

    #[tokio::test]
    async fn a_sign_in_change_during_the_meter_check_discards_both_answers() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, _) = switch_fixture(home).await;
        let before = state.snapshot().await.accounts;
        let folder = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        let marker = folder.join("antigravity-oauth-token-unified");
        std::fs::write(home.join("empty"), []).unwrap();
        let _ = signed_in_as(home, "two@example.com");
        let changing = home.join("changing");
        vapor_test_support::write_ready_script(
            &changing,
            r#"#!/bin/sh
if [ "$1" = "--settings" ]; then
    mv "${0%/*}/empty" "${0%/*}/.gemini/antigravity-cli/antigravity-oauth-token-unified"
fi
exec "${0%/*}/agy" "$@"
"#,
            0o700,
        );
        state
            .probe_local_usage_with_home_and_bins(
                home,
                changing.to_str().unwrap(),
                "missing",
                "missing",
            )
            .await
            .unwrap();
        assert!(marker.exists());
        assert_eq!(state.local_snapshot().await.accounts, before);
    }

    #[tokio::test]
    async fn two_parked_matches_ask_the_person_to_choose() {
        let dir = tempfile::tempdir().unwrap();
        let (state, first, _) = switch_fixture(dir.path()).await;
        let mut rows = state.snapshot().await.accounts;
        rows.push(make_agy(
            "antigravity:three",
            "TWO@example.com",
            state.host_id(),
            ExclusiveSlotState::Parked,
            0,
        ));
        state.note_unmatched_login(Some("two@example.com"), None);
        assert_eq!(
            state.login_trouble(&rows),
            BTreeMap::from([(
                first,
                "Antigravity is signed in to two@example.com. Choose which login to use."
                    .to_owned()
            )])
        );
        let third = rows.last().unwrap().clone();
        state.ledger().write().await.upsert_account(third.clone());
        assert!(state.save_account(third, true).await.is_err());
        assert!(state.has_unmatched_login());
        let _guard = begin_switch(&state, ProviderKind::Antigravity).unwrap();
        assert!(state.login_trouble(&rows).is_empty());
    }

    #[tokio::test]
    async fn an_unknown_account_gives_its_usage_to_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        // Capture Trouble::note's actual stderr without redirecting other tests.
        const CHILD: &str = "VAPOR_UNKNOWN_LOGIN_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "slot_switch::tests::an_unknown_account_gives_its_usage_to_nobody",
                    "--nocapture",
                ])
                .env_clear()
                .env("HOME", home)
                .env("PATH", "/usr/bin:/bin")
                .env(CHILD, "1")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{log}");
            let line = log
                .lines()
                .find(|line| line.contains("no new usage reading for antigravity:one:"))
                .unwrap();
            assert!(line.contains("another Google account is signed in"));
            assert!(log.contains("no new usage reading for [redacted]: no answer"));
            assert!(!log.contains('@'));
            return;
        }
        let (state, first, second) = switch_fixture(home).await;
        let named = AccountId("antigravity:alex@example.com".into());
        let silent = BTreeMap::from([(named, "no answer".to_owned())]);
        state.usage_trouble().note(silent, None);
        let parked = state.account(&second).await.unwrap();
        let mut expected = state.account(&first).await.unwrap();
        expected.usage = None;
        let mut events = state.subscribe();
        let agy = signed_in_as(home, "sam@example.com");
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        assert_eq!(state.account(&first).await.unwrap(), expected);
        assert_eq!(state.account(&second).await.unwrap(), parked);
        let warnings = || {
            crate::home::usage::read(&state)
                .logins
                .into_iter()
                .filter_map(|login| Some((login.id, login.trouble?)))
                .collect::<Vec<_>>()
        };
        let warning =
            "Antigravity is signed in to sam@example.com. Add it, or sign in to this login again.";
        assert_eq!(warnings(), [(first.0.clone(), warning.to_owned())]);
        assert!(!state.usage_trouble().all()[&first].contains('@'));
        let saved = std::fs::read_to_string(home.join("pool.json")).unwrap();
        assert!(!saved.contains("sam@example.com"));
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, PoolEvent::UsageObserved { .. }));
        }

        // A failed status check on a later lease release cannot give
        // permission to sign the unknown account out.
        for _ in 0..2 {
            let result = state
                .switch_exclusive_slot_with(
                    &second,
                    false,
                    Arc::new(NoSignIn),
                    || panic!("the person must decide first"),
                    Arc::new(|| Box::pin(async { None }) as Email),
                )
                .await
                .unwrap();
            assert!(!result.switched);
            assert!(result.reason.unwrap().contains("account changed"));
        }

        let agy = signed_in_as(home, "one@example.com");
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        assert!(!state.has_unmatched_login());
        assert!(!state.usage_trouble().all().contains_key(&first));
        assert!(warnings().is_empty());
        assert!(state.account(&first).await.unwrap().usage.is_some());
        assert!(sign_ins(&state).is_empty());
    }

    #[tokio::test]
    async fn nothing_moves_without_an_address() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, _) = switch_fixture(home).await;
        let before = state.snapshot().await.accounts;
        let agy = signed_in_as(home, "");
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        assert_eq!(state.local_snapshot().await.accounts, before);
    }

    #[tokio::test]
    async fn an_old_reading_says_why_there_is_no_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, _) = switch_fixture(home).await;
        let trouble = async |agy: &str| {
            state
                .probe_local_usage_with_home_and_bins(home, agy, "missing", "missing")
                .await
                .unwrap();
            state.usage_trouble().all().remove(&first)
        };
        // The client answers, but it doesn't name its account.
        let agy = signed_in_as(home, "");
        let nameless = "Antigravity didn't say who is signed in";
        assert_eq!(
            trouble(agy.to_str().unwrap()).await.as_deref(),
            Some(nameless)
        );
        // It doesn't answer at all.
        let missing = trouble(home.join("missing").to_str().unwrap()).await;
        assert!(missing.unwrap().starts_with("Antigravity didn't start"));
        let agy = signed_in_as(home, "one@example.com");
        assert_eq!(trouble(agy.to_str().unwrap()).await, None);
    }

    #[tokio::test]
    async fn a_hold_stays_where_it_was_put() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, second) = switch_fixture(home).await;
        let agy = signed_in_as(home, "TWO@example.com");
        state
            .hold_account(&second, "pause".into())
            .await
            .unwrap()
            .unwrap();
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        let pool = crate::state::load_snapshot(&home.join("pool.json")).unwrap();
        let active = pool.accounts.iter().find(|row| row.id == second).unwrap();
        assert_eq!(slot_meta(active).state, ExclusiveSlotState::Active);
        assert_eq!(
            active.readiness,
            AccountReadiness::Held {
                reason: "pause".into()
            }
        );
        assert_eq!(
            state.account(&first).await.unwrap().readiness,
            AccountReadiness::Ready
        );
        assert_eq!(
            plan_slot_switch(
                &pool.accounts,
                &[],
                ProviderKind::Antigravity,
                state.host_id(),
                pool.generated_at_secs,
                &[]
            ),
            SlotSwitchPlan::WaitForReset {
                earliest_reset_secs: None
            }
        );

        // A switch may already have been queued before the sign-in.
        let driver = Arc::new(FakeDriver::default());
        let result = state
            .switch_exclusive_slot_with(
                &first,
                false,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                Arc::new(confirmed),
            )
            .await
            .unwrap();
        assert!(!result.switched);
        assert!(result.reason.unwrap().contains("choose Resume"));
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);
        assert_eq!(state.snapshot().await.accounts, pool.accounts);
    }

    #[tokio::test]
    async fn a_failed_save_leaves_both_logins_and_the_meter_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, _) = switch_fixture(home).await;
        let agy = signed_in_as(home, "TWO@example.com");
        let before = state.snapshot().await;
        let revisions = state.ledger().read().await.account_revisions();
        let mut events = state.subscribe();
        // A directory at the destination makes the final rename fail even as root.
        std::fs::create_dir(home.join("pool.json")).unwrap();
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap_err();
        assert_eq!(state.local_snapshot().await.accounts, before.accounts);
        assert_eq!(state.ledger().read().await.account_revisions(), revisions);
        assert!(sign_ins(&state).is_empty());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn a_sign_in_outside_vapor_moves_the_active_login() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, second) = switch_fixture(home).await;
        let folder = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        let mut original = state.account(&first).await.unwrap();
        original.config_dir = Some(folder.to_string_lossy().into_owned());
        state.ledger().write().await.upsert_account(original);

        let agy = signed_in_as(home, "TWO@example.com");
        let mut events = state.subscribe();
        let pool = state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        let shown = state.local_snapshot().await;
        let signed_in = shown.accounts.iter().find(|row| {
            row.facets
                .get(vapor_proto::NATIVE_LOGIN)
                .and_then(|login| login["email"].as_str())
                .is_some_and(|email| email.eq_ignore_ascii_case("two@example.com"))
        });
        assert_eq!(
            signed_in.expect("the client reported its address").id,
            second
        );
        let saved = crate::state::load_snapshot(&home.join("pool.json")).unwrap();
        for snapshot in [&pool, &saved] {
            let row = |id: &AccountId| snapshot.accounts.iter().find(|a| &a.id == id).unwrap();
            let parked = row(&first);
            let active = row(&second);
            assert_eq!(slot_meta(active).state, ExclusiveSlotState::Active);
            assert_eq!(slot_meta(parked).state, ExclusiveSlotState::Parked);
            assert_eq!(active.config_dir.as_deref(), folder.to_str());
            assert!(parked.config_dir.is_none());
            assert!(parked.usage.is_none());
            let usage = active.usage.as_ref().unwrap();
            assert_eq!(usage.weekly.as_ref().unwrap().used, BasisPoints::FULL);
        }
        let mut changed = BTreeSet::new();
        while let Ok(event) = events.try_recv() {
            match event {
                PoolEvent::AccountUpdated(row) => {
                    changed.insert(row.id);
                }
                PoolEvent::UsageObserved { account_id, .. } => assert_eq!(account_id, second),
                _ => {}
            }
        }
        assert_eq!(changed, BTreeSet::from([first.clone(), second.clone()]));
        let plan = plan_slot_switch(
            &pool.accounts,
            &pool.leases,
            ProviderKind::Antigravity,
            state.host_id(),
            pool.generated_at_secs,
            &[],
        );
        assert!(
            matches!(plan, SlotSwitchPlan::SwitchTo { from: Some(from), to, .. }
            if from == second && to == first)
        );
        // A second reading of the same account is not another sign-in.
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        one_outside_sign_in(&state, &first, &second);
    }

    async fn use_local_pin(state: &DaemonState, id: &AccountId) {
        let mut row = state.ledger().read().await.get_account(id).unwrap().clone();
        row.pinned_host = Some(HostId("local".into()));
        state.upsert_account(row).await.unwrap();
    }

    #[tokio::test]
    async fn switching_away_from_an_unregistered_local_owner_preserves_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None)
            .with_home_dir(dir.path().to_owned());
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
                after_sign_in(confirmed),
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

    #[tokio::test]
    async fn turning_off_switches_still_allows_a_manual_switch() {
        use vapor_proto::settings::Setting::SwitchLogins;

        let dir = tempfile::tempdir().unwrap();
        let (state, _, target) = switch_fixture(dir.path()).await;
        let driver = Arc::new(FakeDriver::default());
        crate::settings::set(&state, [(SwitchLogins, false)].into(), false)
            .await
            .unwrap();
        for manual in [false, true] {
            let result = state
                .switch_exclusive_slot_with(
                    &target,
                    manual,
                    driver.clone(),
                    || Box::new(DummyBrowser::Online),
                    after_sign_in(confirmed),
                )
                .await
                .unwrap();
            assert_eq!(result.switched, manual, "{:?}", result.reason);
            assert_eq!(
                driver.sign_outs.load(Ordering::Relaxed),
                usize::from(manual)
            );
            assert_eq!(driver.sign_ins.load(Ordering::Relaxed), usize::from(manual));
        }
    }

    #[tokio::test]
    async fn an_outside_sign_in_alone_cannot_lift_a_provider_block() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, _, target) = switch_fixture(home).await;
        let held = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: "Your account is blocked due to a Terms of Service violation.".into(),
        };
        state
            .ledger()
            .write()
            .await
            .observe_account_readiness(&target, held.clone())
            .unwrap();

        let agy = signed_in_as(home, "two@example.com");
        let status_only = home.join("status-only");
        vapor_test_support::write_ready_script(
            &status_only,
            r#"#!/bin/sh
[ "$1" = "--settings" ] || exit 1
exec "${0%/*}/agy" "$@"
"#,
            0o700,
        );
        state
            .probe_local_usage_with_home_and_bins(
                home,
                status_only.to_str().unwrap(),
                "missing",
                "missing",
            )
            .await
            .unwrap();
        let row = state.account(&target).await.unwrap();
        assert_eq!(slot_meta(&row).state, ExclusiveSlotState::Active);
        assert_eq!(row.readiness, held);

        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        let row = state.account(&target).await.unwrap();
        assert!(!vapor_providers::interrupted::account_held(&row));
        assert_eq!(row.usage.unwrap().weekly.unwrap().used, BasisPoints::FULL);
    }

    #[tokio::test]
    async fn a_provider_block_never_starts_a_slot_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, target) = switch_fixture(dir.path()).await;
        let driver = Arc::new(FakeDriver::default());
        let notice = "Your account is blocked due to a Terms of Service violation.";
        let held = AccountReadiness::Limited {
            resets_at_secs: None,
            reason: notice.into(),
        };
        state
            .ledger()
            .write()
            .await
            .observe_account_readiness(&target, held.clone())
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
        assert!(!result.switched);
        assert_eq!(result.reason.as_deref(), Some(notice));
        assert_eq!(driver.sign_outs.load(Ordering::Relaxed), 0);
        assert_eq!(driver.sign_ins.load(Ordering::Relaxed), 0);
        let mut ledger = state.ledger().write().await;
        let row = ledger.get_account(&target).unwrap().clone();
        assert_eq!(
            observe_login(&mut ledger, row, AccountReadiness::Ready).readiness,
            held
        );
    }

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
                    after_sign_in(confirmed),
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
                after_sign_in(move || {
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
                let reason = result.reason.unwrap();
                assert!(reason.contains("instead of") && !reason.contains('@'));
                let row = state.account(&target).await.unwrap();
                assert_eq!(slot_meta(&row).last_switch_error, Some(reason));
                (ExclusiveSlotState::Parked, AccountReadiness::SignedOut)
            } else {
                (ExclusiveSlotState::Active, AccountReadiness::Ready)
            };
            check_held_slot(dir.path(), &target, slot, until, after).await;
        }
    }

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

    // Vapor signed the old account out, and the new one didn't get in.
    async fn signed_out_slot(dir: &std::path::Path) -> (DaemonState, AccountId, AccountId) {
        let (state, first, second) = switch_fixture(dir).await;
        let driver = FakeDriver {
            fail: Some(SwitchFailure::new("failed")),
            ..Default::default()
        };
        // An account that Vapor doesn't know was signed in before.
        let stranger = || Box::pin(async { Some("sam@example.com".into()) }) as Email;
        let result = state
            .switch_exclusive_slot_with(
                &second,
                true,
                Arc::new(driver),
                || Box::new(DummyBrowser::Online),
                Arc::new(stranger),
            )
            .await
            .unwrap();
        assert!(!result.switched);
        for id in [&first, &second] {
            let slot = slot_meta(&state.account(id).await.unwrap());
            assert_eq!(slot.state, ExclusiveSlotState::Parked);
        }
        (state, first, second)
    }

    #[tokio::test]
    async fn a_pass_without_a_reading_still_looks_for_a_login_with_room() {
        // Nobody is signed in after a switch that failed.
        let dir = tempfile::tempdir().unwrap();
        let (state, first, _) = signed_out_slot(dir.path()).await;
        let pass = async |state: &DaemonState, home: &std::path::Path| {
            state
                .probe_local_usage_with_home_and_bins(home, "missing", "missing", "missing")
                .await
                .unwrap();
            std::mem::take(&mut *lock(&state.slot_switches().planned))
        };
        assert_eq!(pass(&state, dir.path()).await, [first]);

        // A full login can still be signed in. Its sign-in stays until the client answers.
        let dir = tempfile::tempdir().unwrap();
        let (state, first, second) = switch_fixture(dir.path()).await;
        let now = DaemonState::now_secs();
        let full = AccountReadiness::Limited {
            resets_at_secs: Some(now + 3_600),
            reason: "limit".into(),
        };
        let set = async |readiness| {
            let mut ledger = state.ledger().write().await;
            ledger.set_account_readiness(&first, readiness).unwrap();
        };
        set(full).await;
        assert!(matches!(
            state.antigravity_plan(now).await,
            SlotSwitchPlan::SwitchTo { .. }
        ));
        assert!(pass(&state, dir.path()).await.is_empty());
        set(AccountReadiness::SignedOut).await;
        assert_eq!(pass(&state, dir.path()).await, [second]);
    }

    #[tokio::test]
    async fn a_login_is_back_when_its_client_reads_its_meter_again() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, second) = switch_fixture(home).await;
        let mut ledger = state.ledger().write().await;
        for id in [&first, &second] {
            ledger
                .set_account_readiness(id, AccountReadiness::SignedOut)
                .unwrap();
        }
        drop(ledger);
        let agy = signed_in_as(home, "one@example.com");
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        let ledger = state.ledger().read().await;
        let provider = |id| {
            let row = ledger.get_account(id).unwrap();
            vapor_core::lease::provider_readiness(row).into_owned()
        };
        assert_eq!(provider(&first), AccountReadiness::Ready);
        assert_eq!(provider(&second), AccountReadiness::SignedOut);
    }

    #[tokio::test]
    async fn after_a_failed_switch_an_automatic_one_goes_on_or_keeps_who_signed_in() {
        for (now_in, signs_out) in [(None, 1), (Some("one@example.com"), 0)] {
            let dir = tempfile::tempdir().unwrap();
            let (state, first, second) = signed_out_slot(dir.path()).await;
            let driver = Arc::new(FakeDriver::default());
            let signing_in = driver.clone();
            let observe = Arc::new(move || {
                if signing_in.sign_ins.load(Ordering::Relaxed) == 0 {
                    Box::pin(async move { now_in.map(str::to_owned) }) as Email
                } else {
                    confirmed()
                }
            });
            let result = state
                .switch_exclusive_slot_with(
                    &second,
                    false,
                    driver.clone(),
                    || Box::new(DummyBrowser::Online),
                    observe,
                )
                .await
                .unwrap();
            assert!(result.switched, "{:?}", result.reason);
            assert_eq!(driver.sign_outs.load(Ordering::Relaxed), signs_out);
            let (active, parked) = if signs_out == 0 {
                (first, second)
            } else {
                (second, first)
            };
            assert_eq!(result.account_id, active);
            let saved = crate::state::load_snapshot(&dir.path().join("pool.json")).unwrap();
            for (id, state) in [
                (active, ExclusiveSlotState::Active),
                (parked, ExclusiveSlotState::Parked),
            ] {
                let row = saved.accounts.iter().find(|row| row.id == id).unwrap();
                assert_eq!(slot_meta(row).state, state);
            }
        }
    }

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
                after_sign_in(move || {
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
                after_sign_in(confirmed),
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
                after_sign_in(confirmed),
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

    #[tokio::test]
    async fn a_switch_blocks_every_local_name_even_without_a_unique_owner() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, b, _) = ambiguous_slot(dir.path()).await;
        let observe = {
            let state = state.clone();
            after_sign_in(move || {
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

    #[tokio::test]
    async fn editing_the_profile_during_sign_in_cannot_leave_it_switching() {
        edit_during_switch(false).await;
    }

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
            after_sign_in(move || {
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

    async fn running_session(state: &DaemonState, first: &AccountId) -> vapor_proto::Lease {
        use_local_pin(state, first).await;
        state
            .acquire_lease(AcquireLeaseRequest {
                session_id: SessionId("running".into()),
                host_id: HostId("local".into()),
                provider: ProviderKind::Antigravity,
                tier: ModelTier::Frontier,
                ttl_secs: 600,
                exclude_accounts: vec![],
                has_queued_images: false,
                allow_model_fallback: false,
                allow_cross_provider: false,
            })
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn adding_the_signed_in_address_reuses_its_registration_and_keeps_leases() {
        for (email, owner, added) in [
            (" TWO@example.com ", "antigravity:two", false),
            ("one@example.com", "antigravity:one", false),
            ("sam@example.com", "antigravity:new", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let (state, first, _) = switch_fixture(home).await;
            let folder = home.join("slot").to_string_lossy().into_owned();
            let mut old = state.account(&first).await.unwrap();
            old.config_dir = Some(folder.clone());
            state.upsert_account(old).await.unwrap();
            let lease = running_session(&state, &first).await;
            let mut incoming = make_agy(
                "antigravity:new",
                email,
                state.host_id(),
                ExclusiveSlotState::Active,
                0,
            );
            incoming.config_dir = Some(folder.clone());
            incoming.usage = None;
            if added {
                let agy = signed_in_as(home, email);
                state
                    .probe_local_usage_with_home_and_bins(
                        home,
                        agy.to_str().unwrap(),
                        "missing",
                        "missing",
                    )
                    .await
                    .unwrap();
                assert!(state.has_unmatched_login());
            } else if owner != first.0 {
                // A switch can see a different parked login before the next meter pass.
                state.note_unmatched_login(Some("two@example.com"), None);
            }
            let mut events = state.subscribe();
            let (saved, new) = state.save_account(incoming, true).await.unwrap();
            assert_eq!(new, added);
            assert_eq!(saved.id.0, owner);
            assert!(!state.has_unmatched_login());
            state.ledger().read().await.verify_invariants().unwrap();
            let disk = crate::state::load_snapshot(&home.join("pool.json")).unwrap();
            assert_eq!(disk.accounts.len(), if added { 3 } else { 2 });
            assert_eq!(disk.leases, [lease]);
            for row in &disk.accounts {
                assert_eq!(
                    slot_meta(row).state == ExclusiveSlotState::Active,
                    row.id.0 == owner
                );
                assert_eq!(
                    row.config_dir.as_ref(),
                    (row.id.0 == owner).then_some(&folder)
                );
                assert_eq!(row.active_sessions, u32::from(row.id == first));
            }
            let mut changed = BTreeSet::new();
            while let Ok(event) = events.try_recv() {
                if let PoolEvent::AccountUpdated(row) = event {
                    changed.insert(row.id);
                }
            }
            if saved.id == first {
                assert!(changed.is_empty());
                assert!(sign_ins(&state).is_empty());
            } else {
                one_outside_sign_in(&state, &first, &saved.id);
                assert_eq!(changed, BTreeSet::from([first, saved.id]));
            }
        }
    }

    #[tokio::test]
    async fn a_failed_add_keeps_the_warning_and_a_changed_sign_in_cancels_the_move() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, _) = switch_fixture(home).await;
        let before = state.snapshot().await.accounts;
        let mut incoming = make_agy(
            "antigravity:new",
            "sam@example.com",
            state.host_id(),
            ExclusiveSlotState::Active,
            0,
        );
        incoming.usage = None;
        state.note_unmatched_login(Some("sam@example.com"), None);
        let path = home.join("pool.json");
        std::fs::create_dir(&path).unwrap();
        assert!(state.save_account(incoming.clone(), true).await.is_err());
        assert_eq!(state.snapshot().await.accounts, before);
        assert!(state.has_unmatched_login());
        assert!(sign_ins(&state).is_empty());
        std::fs::remove_dir(path).unwrap();

        let folder = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::File::create_new(folder.join("antigravity-oauth-token-unified")).unwrap();
        let (saved, added) = state.save_account(incoming, true).await.unwrap();
        assert!(added);
        assert_eq!(slot_meta(&saved).state, ExclusiveSlotState::Parked);
        assert_eq!(
            slot_meta(&state.account(&first).await.unwrap()).state,
            ExclusiveSlotState::Active
        );
        assert!(state.has_unmatched_login());
        assert!(sign_ins(&state).is_empty());
    }

    #[tokio::test]
    async fn the_old_sessions_still_hold_the_slot_after_an_outside_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (state, first, second) = switch_fixture(home).await;
        let lease = running_session(&state, &first).await;
        assert_eq!(lease.account_id, first);
        let agy = signed_in_as(home, "two@example.com");
        state
            .probe_local_usage_with_home_and_bins(home, agy.to_str().unwrap(), "missing", "missing")
            .await
            .unwrap();
        assert_eq!(
            state.renew_lease(lease.token, 900).await.unwrap(),
            vapor_core::Renewal::Kept
        );

        let state = DaemonState::load_for_host(
            Default::default(),
            Some(home.join("pool.json")),
            None,
            state.host_id().clone(),
        )
        .unwrap()
        .with_home_dir(home.to_owned());
        let parked = state.account(&first).await.unwrap();
        assert_eq!(slot_meta(&parked).state, ExclusiveSlotState::Parked);
        assert_eq!(
            (parked.active_sessions, parked.active_frontier_sessions),
            (1, 1)
        );
        assert_eq!(state.account(&second).await.unwrap().active_sessions, 0);
        state.ledger().read().await.verify_invariants().unwrap();
        let now = DaemonState::now_secs();
        assert_eq!(
            state.antigravity_plan(now).await,
            SlotSwitchPlan::DrainRequired {
                active_account_id: second.clone(),
                target_account_id: first.clone(),
                active_lease_count: 1,
            }
        );
        // Even a request already queued before the lease must wait.
        let blocked = state
            .switch_exclusive_slot_with(
                &first,
                false,
                Arc::new(NoSignIn),
                || panic!("the session is still running"),
                Arc::new(confirmed),
            )
            .await
            .unwrap();
        assert!(!blocked.switched);
        assert!(blocked.reason.unwrap().contains("1 active session lease"));
        assert!(state.release_lease(lease.token).await.unwrap());
        assert!(matches!(state.antigravity_plan(now).await,
            SlotSwitchPlan::SwitchTo { from: Some(from), to, .. } if from == second && to == first));
    }

    #[tokio::test]
    async fn what_an_older_session_reports_counts_for_neither_login() {
        for reason in [
            "Antigravity usage limit reached",
            "Your account is blocked due to a Terms of Service violation.",
            vapor_providers::interrupted::ANTIGRAVITY_SIGN_IN_EXPIRED,
        ] {
            for parked in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let home = dir.path();
                let (state, first, _) = switch_fixture(home).await;
                let lease = running_session(&state, &first).await;
                if parked {
                    let agy = signed_in_as(home, "two@example.com");
                    let agy = agy.to_str().unwrap();
                    state
                        .probe_local_usage_with_home_and_bins(home, agy, "missing", "missing")
                        .await
                        .unwrap();
                }
                let seen = async || {
                    let marks = state.quota_history(None, 0).unwrap().marks.len();
                    (state.accounts().await, marks)
                };
                let before = seen().await;
                let provider = ProviderKind::Antigravity;
                state
                    .note_limit_seen(&lease.session_id, &first, provider, reason)
                    .await
                    .unwrap();
                assert_eq!(seen().await == before, parked, "{reason}");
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
        let renewal = state.renew_lease(lease.token, 600).await.unwrap();
        assert_eq!(renewal, vapor_core::Renewal::Kept);
        let state = DaemonState::load_for_host(
            Default::default(),
            Some(tmp.path().join("pool.json")),
            None,
            state.host_id().clone(),
        )
        .unwrap()
        .with_home_dir(tmp.path().to_owned());
        let driver = Arc::new(FakeDriver::default());
        let blocked = state
            .switch_exclusive_slot_with(
                &b,
                true,
                driver.clone(),
                || Box::new(DummyBrowser::Online),
                after_sign_in(confirmed),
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
                after_sign_in(confirmed),
            )
            .await
            .expect("switch call");
        assert!(
            ok.switched,
            "expected switch to succeed, got: {:?}",
            ok.reason
        );
        assert!(sign_ins(&state).is_empty());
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
    async fn the_health_report_reflects_recorded_signals() {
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

        state.vapor_store().unwrap();
        let latency = HarnessHealthEventKind::LatencyMs;
        state.record_internal_health_event(&a.id, a.provider, latency, 1_500);

        let report = state
            .health_comparison_report(Some(ProviderKind::Antigravity))
            .await;
        assert_eq!(report.harnesses.len(), 1);
        assert_eq!(report.harnesses[0].ttft_p50_ms, Some(1_500));
    }
}
