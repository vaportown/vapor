//! Claude Code sign-in expiry on this host: what each probe pass read, the facet the
//! harness list shows, automatic renewal through Vapor Browser, and the needs-you
//! record Vapor opens when it cannot renew.
//!
//! A probe pass reads `loginExpiresAt` from `claude auth status --json` for each
//! local Claude profile one harness owns. Renewal starts a week before the latest end
//! or a day before the earliest, whichever comes first.
//! Vapor runs `claude auth login`, opens the authorize page in the
//! harness's Vapor Browser profile, and clicks Authorize for the same account (see
//! `vapor_providers::claude_login`). When that fails, one `auth` record keyed
//! `claude-login-expiry:<harness>` tells the person what to do, and automatic
//! renewal waits six hours before it tries that harness again. The record resolves
//! as cleared once the expiry moves out of the window, by Vapor or by `/login`
//! elsewhere, or the harness is removed.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use vapor_events::Trust;
use vapor_notify::{
    AnswerPath, Content, How, Need, Origin, Reason, Refs, Request, RequestAction, Urgency,
};
use vapor_proto::{AccountId, AccountRecord, ProviderKind, RenewSignInResponse};
use vapor_providers::browser::{BrowserTransport, HttpBrowserClient};
use vapor_providers::claude_auth;
use vapor_providers::claude_login::{self as login, CliLogin, Expiry, Renewal, Signer};
use vapor_store::locks::Mutex as StdMutex;
use vapor_store::notifications::{Step, Write, fresh_id};

use crate::home::needs::SignIn;
use crate::state::DaemonState;

/// The facet a local snapshot shows on a Claude harness whose expiry Vapor read.
pub(crate) const FACET: &str = "vapor-claude-login";
/// The key of a harness's expiry record is this, then the harness id.
pub(crate) const KEY_PREFIX: &str = "claude-login-expiry:";
/// The action that asks Vapor to renew; Vapor's action ids are fixed, and `approve`
/// labelled "Renew sign-in" is the one that fits.
pub(crate) const RENEW_ACTION: &str = "approve";
/// How long automatic renewal waits after it failed for a harness.
const RETRY_AFTER_SECS: u64 = 6 * 3_600;

/// One reading of a harness's sign-in expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reading {
    pub expiry: Expiry,
    pub observed_at_secs: u64,
    /// Read by a renewal rather than a probe pass.
    pub renewed: bool,
}

/// Builds the Vapor Browser client one renewal uses.
pub(crate) type BrowserFactory = Arc<dyn Fn() -> Box<dyn BrowserTransport> + Send + Sync>;

/// In memory only: after a restart, the first probe pass reads every expiry again.
#[derive(Default)]
pub(crate) struct LoginNotes {
    readings: StdMutex<BTreeMap<AccountId, Reading>>,
    /// The canonical profile folders a renewal holds, so two harness ids that name
    /// one folder never run two logins in it.
    profiles: StdMutex<BTreeSet<PathBuf>>,
    /// When renewal last failed for each harness, and why.
    failed: StdMutex<BTreeMap<AccountId, (u64, String)>>,
    /// The expiry the person dismissed a harness's record for.
    dismissed: StdMutex<BTreeMap<AccountId, u64>>,
    /// The logins whose folder Vapor found out, with that folder and the name that proves it.
    found: StdMutex<BTreeMap<AccountId, (String, String)>>,
    // Tests start a renewal only when they ask for one.
    #[cfg(test)]
    auto: AtomicBool,
}

fn lock<T>(m: &StdMutex<T>) -> vapor_store::locks::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl LoginNotes {
    pub(crate) fn reading(&self, id: &AccountId) -> Option<Reading> {
        lock(&self.readings).get(id).copied()
    }

    /// Shows the last reading on a Claude row as the `vapor-claude-login` facet.
    pub(crate) fn present(&self, row: &mut AccountRecord) {
        row.facets.remove(FACET);
        if row.provider != ProviderKind::Claude {
            return;
        }
        if let Some(r) = self.reading(&row.id) {
            row.facets.insert(
                FACET.into(),
                json!({"expires_at_secs": r.expiry.latest, "observed_at_secs": r.observed_at_secs}),
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn set_auto(&self, on: bool) {
        self.auto.store(on, Ordering::Relaxed);
    }
}

/// What to do about one harness's sign-in after a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    Renew,
    Notify,
    Clear,
    Wait,
}

/// The pure rule: clear the record once the expiry leaves the window; hold off
/// entirely when the person dismissed the record for this expiry; otherwise renew
/// automatically, at most once every six hours after a failure, and keep the record
/// open between tries.
pub(crate) fn plan(
    expiry: Option<Expiry>,
    now: u64,
    renewing: bool,
    auto: bool,
    failed_at: Option<u64>,
    dismissed: Option<u64>,
) -> Plan {
    // The client can omit the date in the middle of a login. The worker
    // owns the item through its last status check.
    if renewing {
        return Plan::Wait;
    }
    let Some(at) = expiry else {
        // Missing data can't confirm that a failed sign-in recovered.
        return if failed_at.is_some() {
            Plan::Wait
        } else {
            Plan::Clear
        };
    };
    if now < at.renew_at() {
        return Plan::Clear;
    }
    if dismissed == Some(at.latest) {
        return Plan::Wait;
    }
    if auto && failed_at.is_none_or(|t| now.saturating_sub(t) >= RETRY_AFTER_SECS) {
        return Plan::Renew;
    }
    Plan::Notify
}

pub(crate) fn renewing(state: &DaemonState, id: &AccountId) -> bool {
    SignIn::running(state, &key(id))
}

fn begin(state: &DaemonState, id: &AccountId) -> Option<Arc<SignIn>> {
    SignIn::begin(state, key(id))
}

/// Holds a canonical profile folder for one renewal until dropped.
struct ProfileGuard {
    state: DaemonState,
    profile: PathBuf,
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        lock(&self.state.claude_logins().profiles).remove(&self.profile);
    }
}

fn hold_profile(state: &DaemonState, profile: &Path) -> Option<ProfileGuard> {
    lock(&state.claude_logins().profiles)
        .insert(profile.to_owned())
        .then(|| ProfileGuard {
            state: state.clone(),
            profile: profile.to_owned(),
        })
}

fn internal(state: &DaemonState) -> Write<'_> {
    Write {
        host: &state.host_id().0,
        request_id: None,
        writer: "",
        trust: Trust::Internal,
        now: crate::notifications_v2::now(),
    }
}

pub(crate) fn key(id: &AccountId) -> String {
    format!("{KEY_PREFIX}{}", id.0)
}

/// The record that asks the person to renew, with `reason` when Vapor tried.
pub(crate) fn content(
    id: &AccountId,
    label: &str,
    expiry: Option<Expiry>,
    now: u64,
    reason: Option<&str>,
) -> Content {
    // A countdown would update the same request on every change of hour or minute.
    let title = match expiry {
        None => format!("Renew the Claude sign-in for {label}"),
        Some(expiry) if expiry.latest <= now => format!("Claude sign-in for {label} expired"),
        Some(expiry) if expiry.earliest.is_some_and(|at| at <= now) => {
            format!("Claude sign-in for {label} may end at any time")
        }
        Some(expiry) => {
            let at = expiry.earliest.unwrap_or(expiry.latest);
            let day =
                vapor_core::usage_outlook::day(at, vapor_os::terminal::utc_offset(at).unwrap_or(0));
            format!("Renew the Claude sign-in for {label} before {day}")
        }
    };
    let ask = sign_in_yourself(id);
    Content {
        need: Need::Auth,
        origin: Origin {
            how: How::Declared,
            signal: "daemon".into(),
        },
        urgency: Urgency::Active,
        title,
        body: Some(match reason {
            Some(reason) if reason.ends_with(&ask) => reason.to_owned(),
            Some(reason) => format!("{reason} {ask}"),
            None => ask,
        }),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: vec![
                RequestAction {
                    id: RENEW_ACTION.into(),
                    label: "Renew sign-in".into(),
                    surfaces: Vec::new(),
                },
                RequestAction {
                    id: "dismiss".into(),
                    label: "Dismiss".into(),
                    surfaces: Vec::new(),
                },
            ],
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }),
        group: None,
        refs: Refs {
            harness: Some(id.0.clone()),
            ..Refs::default()
        },
    }
}

pub(crate) fn notify(
    state: &DaemonState,
    id: &AccountId,
    label: &str,
    expiry: impl Into<Expiry>,
    reason: Option<&str>,
) {
    let now = DaemonState::now_secs();
    tell(
        state,
        &key(id),
        content(id, label, Some(expiry.into()), now, reason),
    );
}

/// Opens the record with this key, or updates the one open when its title or body
/// would change; a probe pass that reads the same expiry writes nothing.
pub(crate) fn tell(state: &DaemonState, key: &str, next: Content) {
    let Ok(db) = state.vapor_store() else {
        return;
    };
    if let Ok(Some(open)) = db.unresolved_notification(key)
        && open.content.title == next.title
        && open.content.body == next.body
    {
        return;
    }
    let written = fresh_id().and_then(|new_id| {
        db.open_notification(internal(state), &new_id, key, next)
            .map(|r| r.map_err(|refused| format!("{refused:?}")))
    });
    match written {
        Ok(_) => crate::notifications_v2::note_written(state, &db),
        Err(err) => eprintln!("vapord: the notification {key} was not recorded: {err}"),
    }
}

fn clear(state: &DaemonState, id: &AccountId) {
    settle(state, &key(id));
}

/// Resolves the record with this key as cleared, when one is open.
pub(crate) fn settle(state: &DaemonState, key: &str) {
    let Ok(db) = state.vapor_store() else {
        return;
    };
    match db.unresolved_notification(key) {
        Ok(Some(row)) => {
            if let Err(err) =
                db.notification_step(internal(state), &row.id, &Step::Resolve(Reason::Cleared))
            {
                eprintln!("vapord: the notification {key} was not resolved: {err}");
            }
            crate::notifications_v2::note_written(state, &db);
        }
        Ok(None) => {}
        Err(err) => eprintln!("vapord: the notification {key} was not read: {err}"),
    }
}

/// What a person can do about any sign-in that Vapor can't renew.
pub(crate) fn sign_in_yourself(id: &AccountId) -> String {
    format!(
        "In Usage, open this login and press “Sign in again…”. Or run `vapor harness login {}`.",
        id.0
    )
}

/// The canonical folder of a Claude profile on this machine that one harness owns.
/// Paths are compared canonical, so a symlink or a trailing slash cannot hide a
/// second owner.
pub(crate) async fn local_profile(state: &DaemonState, account: &AccountRecord) -> Option<PathBuf> {
    let host = state.host_id();
    let canonical = |dir: Option<&String>| -> Option<PathBuf> {
        let path = Path::new(dir?);
        path.is_absolute()
            .then(|| path.canonicalize().ok())
            .flatten()
    };
    let profile = canonical(account.config_dir.as_ref())?;
    let owners = state
        .accounts()
        .await
        .into_iter()
        .filter(|other| {
            other.provider == ProviderKind::Claude
                && crate::trail::local_enrollment(other, host)
                && canonical(other.config_dir.as_ref()).as_ref() == Some(&profile)
        })
        .count();
    (account.provider == ProviderKind::Claude
        && crate::trail::local_enrollment(account, host)
        && owners == 1
        && profile.is_dir())
    .then_some(profile)
}

/// Why the renewal of a harness did not start: a refusal that records nothing.
const PROFILE_BUSY: &str = "A renewal for this Claude profile is already running.";

pub(crate) fn default_browser() -> BrowserFactory {
    Arc::new(|| {
        use vapor_providers::claude_reset::{resolve_browser_token, resolve_browser_url};
        Box::new(HttpBrowserClient::new(
            &resolve_browser_url(),
            resolve_browser_token().as_deref(),
        ))
    })
}

impl DaemonState {
    /// Records what one probe pass read, then renews, notifies, or clears for each
    /// harness it read.
    pub(crate) async fn note_claude_logins(&self, readings: crate::probe::LoginReadings) {
        let now = Self::now_secs();
        for (id, at) in &readings {
            let mut map = lock(&self.claude_logins().readings);
            match at {
                // A pass that read the status before a renewal finished must not
                // put the old expiry back and start a second renewal.
                Some(at)
                    if map.get(id).is_some_and(|r| {
                        r.renewed
                            && r.expiry.latest > at.latest
                            && now.saturating_sub(r.observed_at_secs) < 600
                    }) => {}
                Some(at) => {
                    map.insert(
                        id.clone(),
                        Reading {
                            expiry: *at,
                            observed_at_secs: now,
                            renewed: false,
                        },
                    );
                }
                None => {
                    map.remove(id);
                }
            }
        }
        for (id, _) in readings {
            self.reconcile_claude_login(&id, now).await;
        }
    }

    async fn reconcile_claude_login(&self, id: &AccountId, now: u64) {
        if self
            .account(id)
            .await
            .as_ref()
            .is_some_and(vapor_providers::interrupted::account_held)
        {
            self.forget_claude_login(id);
            return;
        }
        let notes = self.claude_logins();
        let reading = notes.reading(id);
        let failed = lock(&notes.failed).get(id).cloned();
        let auto = crate::settings::is_on(self, vapor_proto::settings::Setting::RenewSignIns);
        #[cfg(test)]
        let auto = auto && notes.auto.load(Ordering::Relaxed);
        let decision = plan(
            reading.map(|r| r.expiry),
            now,
            renewing(self, id),
            auto,
            failed.as_ref().map(|(at, _)| *at),
            lock(&notes.dismissed).get(id).copied(),
        );
        match decision {
            Plan::Clear => {
                // A signed-out client has no expiry to report. Keep the failed
                // turn's request until a probe confirms the login is back.
                if reading.is_none()
                    && self.account(id).await.is_some_and(|account| {
                        *vapor_core::lease::provider_readiness(&account)
                            == vapor_proto::AccountReadiness::SignedOut
                    })
                {
                    return;
                }
                lock(&notes.failed).remove(id);
                lock(&notes.dismissed).remove(id);
                clear(self, id);
            }
            Plan::Wait => {}
            Plan::Notify => {
                let (Some(reading), Some(account)) = (reading, self.account(id).await) else {
                    return;
                };
                notify(
                    self,
                    id,
                    &account.label,
                    reading.expiry,
                    failed.as_ref().map(|(_, why)| why.as_str()),
                );
            }
            Plan::Renew => {
                let Some(guard) = begin(self, id) else {
                    return;
                };
                let state = self.clone();
                let id = id.clone();
                crate::spawn_background(async move {
                    let bin = vapor_providers::claude_auth::bin();
                    let outcome = state
                        .renew_with(&id, false, guard, bin, default_browser())
                        .await;
                    if let Ok(response) = outcome {
                        eprintln!(
                            "vapord: automatic Claude sign-in renewal for {}: {}",
                            id.0,
                            if response.renewed {
                                "renewed"
                            } else {
                                "not renewed"
                            }
                        );
                    }
                });
            }
        }
    }

    /// `vapor harness renew`, or the person's Renew action: renews now, whatever the
    /// automatic retry wait.
    pub async fn renew_claude_sign_in(&self, id: &AccountId) -> io::Result<RenewSignInResponse> {
        let Some(guard) = begin(self, id) else {
            return Ok(refused(
                id,
                "A renewal for this harness is already running. Choose Open browser in Needs you if Claude asks you to sign in.",
            ));
        };
        self.renew_with(
            id,
            true,
            guard,
            vapor_providers::claude_auth::bin(),
            default_browser(),
        )
        .await
    }

    pub(crate) async fn renew_with(
        &self,
        id: &AccountId,
        manual: bool,
        guard: Arc<SignIn>,
        bin: String,
        browser: BrowserFactory,
    ) -> io::Result<RenewSignInResponse> {
        self.subscription_access()?;
        let Some(account) = self.account(id).await else {
            return Ok(refused(id, "No harness has this id."));
        };
        if vapor_providers::interrupted::account_held(&account)
            && let vapor_proto::AccountReadiness::Limited { reason, .. } =
                vapor_core::lease::provider_readiness(&account).as_ref()
        {
            return Ok(refused(id, reason));
        }
        if account.provider != ProviderKind::Claude {
            return Ok(refused(
                id,
                "Only a Claude Code harness has a sign-in Vapor renews.",
            ));
        }
        // The other route to this login runs in a Rex pane. Never invalidate
        // its code by starting another client, even after a daemon restart.
        let turn = self.session_turn().lock().await;
        let pane = crate::rex_link::waiting_sign_in(self, &id.0).await;
        drop(turn);
        match pane {
            Ok(None) => {}
            Ok(Some(block))
                if !manual
                    || (!guard.cancelled()
                        && crate::rex_link::focus_sign_in(self, &block).await.is_ok()) =>
            {
                return Ok(refused(id, "Finish the sign-in in Claude Code."));
            }
            _ => {
                let why = "Vapor couldn't check the sign-in in Rex. Check Claude Code before starting another sign-in.";
                if manual {
                    guard.if_current(|| {
                        let expiry = self.claude_logins().reading(id).map(|r| r.expiry);
                        tell(
                            self,
                            &key(id),
                            content(id, &account.label, expiry, Self::now_secs(), Some(why)),
                        );
                    });
                }
                return Ok(refused(id, why));
            }
        }
        let (result, expires_before) = match self
            .attempt(&account, manual, &bin, browser, guard.clone())
            .await
        {
            Err(busy) if busy == PROFILE_BUSY => return Ok(refused(id, PROFILE_BUSY)),
            other => other.unwrap_or_else(|reason| (Err(reason), None)),
        };
        // A login can be removed or replaced while the page waits.
        let changed = || refused(id, "The login changed during sign-in. Check it in Usage.");
        if !self.account(id).await.is_some_and(|current| {
            current.provider == account.provider
                && current.config_dir == account.config_dir
                && current.host_id == account.host_id
                && current.pinned_host == account.pinned_host
                && !vapor_providers::interrupted::account_held(&current)
        }) {
            return Ok(changed());
        }
        let now = Self::now_secs();
        let notes = self.claude_logins();
        Ok(guard
            .if_current(|| match result {
                Ok(expires_at) => {
                    lock(&notes.readings).insert(
                        id.clone(),
                        Reading {
                            expiry: expires_at,
                            observed_at_secs: now,
                            renewed: true,
                        },
                    );
                    lock(&notes.failed).remove(id);
                    lock(&notes.dismissed).remove(id);
                    clear(self, id);
                    RenewSignInResponse {
                        account_id: id.clone(),
                        renewed: true,
                        expires_at_secs: Some(expires_at.latest),
                        reason: None,
                    }
                }
                Err(reason) => {
                    lock(&notes.failed).insert(id.clone(), (now, reason.clone()));
                    lock(&notes.dismissed).remove(id);
                    let expires = notes.reading(id).map(|r| r.expiry).or(expires_before);
                    if expires.is_some() || manual {
                        tell(
                            self,
                            &key(id),
                            content(id, &account.label, expires, now, Some(&reason)),
                        );
                    }
                    RenewSignInResponse {
                        account_id: id.clone(),
                        renewed: false,
                        expires_at_secs: expires.map(|at| at.latest),
                        reason: Some(reason),
                    }
                }
            })
            .unwrap_or_else(changed))
    }

    /// One try: the new expiry, or why not, and the expiry read before it.
    async fn attempt(
        &self,
        account: &AccountRecord,
        manual: bool,
        bin: &str,
        browser: BrowserFactory,
        waiting: Arc<SignIn>,
    ) -> Result<(Result<Expiry, String>, Option<Expiry>), String> {
        let by_hand = |why: &str| {
            Ok((
                Err(format!("{why} {}", sign_in_yourself(&account.id))),
                None,
            ))
        };
        let Some(profile) = local_profile(self, account).await else {
            return by_hand("Vapor can't renew this sign-in by itself.");
        };
        let Some(_profile_guard) = hold_profile(self, &profile) else {
            return Err(PROFILE_BUSY.into());
        };
        let before = crate::trail::claude_status(bin, &profile).await;
        let Some(signer) = before.as_ref().and_then(Signer::from_status) else {
            return by_hand("Claude Code isn't signed in.");
        };
        let driven = {
            let state = self.clone();
            let (id, label, email, profile, bin) = (
                account.id.clone(),
                account.label.clone(),
                signer.email.clone(),
                profile.clone(),
                bin.to_owned(),
            );
            let expires = signer.expiry;
            let worker = waiting.clone();
            // A panic in the blocking job is a failure too, with the same retry
            // wait, so a broken renewal cannot start again on every pass.
            crate::blocking::run(move || {
                drive_login(
                    &state, &id, &label, &email, &profile, &bin, expires, manual, browser, &worker,
                )
            })
            .await
            .unwrap_or_else(|_| Err("The renewal stopped unexpectedly.".into()))
        };
        waiting.closed();
        let result = match driven {
            Ok(()) => {
                claude_auth::ask_again(&profile);
                let after = crate::trail::claude_status(bin, &profile).await;
                signer.renewed_by(after.as_ref(), Self::now_secs())
            }
            Err(reason) => Err(reason),
        };
        Ok((result, signer.expiry))
    }

    /// Finds the folder of a login that was saved without one. Its renewal, its reset offer,
    /// and its summaries need the folder.
    pub(crate) async fn find_claude_folder(&self) -> bool {
        let home = self.effective_home_dir();
        let mut ledger = self.ledger().write().await;
        let (saved, unsaved): (Vec<_>, Vec<_>) = ledger
            .accounts()
            .filter(|row| {
                row.provider == ProviderKind::Claude
                    && crate::trail::local_enrollment(row, self.host_id())
            })
            .cloned()
            .partition(|row| row.config_dir.as_deref().is_some_and(|dir| !dir.is_empty()));
        for mut row in unsaved {
            let Some(folder) = claude_auth::unsaved_folder(&row, &home) else {
                continue;
            };
            // On a Mac, that login and this one can be two accounts in one folder.
            if saved
                .iter()
                .filter_map(|other| other.config_dir.as_deref())
                .any(|dir| claude_auth::same_folder(Path::new(dir), &folder))
            {
                return false;
            }
            self.remember_claude_folder(&mut row, folder.to_string_lossy().into_owned());
            ledger.upsert_account(row);
            return true;
        }
        false
    }

    /// Keep the proven folder in memory until a rename makes the original label unusable.
    pub(crate) fn remember_claude_folder(&self, row: &mut AccountRecord, folder: String) {
        let proof = (folder.clone(), row.label.clone());
        lock(&self.claude_logins().found).insert(row.id.clone(), proof);
        row.config_dir = Some(folder);
    }

    /// Leaves out the folder that [`Self::find_claude_folder`] found, so that the file stays
    /// one that Vapor 0.7 starts this login from. After a rename the name proves nothing, so
    /// the folder is saved.
    pub(crate) fn as_saved(&self, rows: &mut [AccountRecord]) {
        let found = lock(&self.claude_logins().found);
        for row in rows {
            if let Some((folder, name)) = found.get(&row.id)
                && row.config_dir.as_ref() == Some(folder)
                && row.label == *name
            {
                row.config_dir = None;
            }
        }
    }

    /// Forgets a removed harness's sign-in and clears its record.
    pub(crate) fn forget_claude_login(&self, id: &AccountId) {
        SignIn::forget(self, &key(id));
        let notes = self.claude_logins();
        lock(&notes.readings).remove(id);
        lock(&notes.failed).remove(id);
        lock(&notes.dismissed).remove(id);
        lock(&notes.found).remove(id);
        clear(self, id);
    }
}

/// The person answered a record: Renew starts a renewal, which may bring the window
/// forward because the person asked; Dismiss quiets the record for this expiry.
pub(crate) fn answered(state: &DaemonState, key: &str, action: &str) {
    let Some(harness) = key.strip_prefix(KEY_PREFIX) else {
        return;
    };
    let id = AccountId(harness.to_owned());
    match action {
        RENEW_ACTION => renew_now(state, &id, default_browser()),
        "dismiss" => {
            if let Some(reading) = state.claude_logins().reading(&id) {
                lock(&state.claude_logins().dismissed).insert(id, reading.expiry.latest);
            }
        }
        _ => {}
    }
}

/// Starts a renewal that may bring its window forward. If one runs, its window comes forward
/// again.
pub(crate) fn renew_now(state: &DaemonState, id: &AccountId, browser: BrowserFactory) {
    let Some(guard) = begin(state, id) else {
        SignIn::reopen(state, &key(id));
        return;
    };
    let (state, id) = (state.clone(), id.clone());
    crate::spawn_background(async move {
        let bin = claude_auth::bin();
        let _ = state.renew_with(&id, true, guard, bin, browser).await;
    });
}

fn refused(id: &AccountId, reason: &str) -> RenewSignInResponse {
    RenewSignInResponse {
        account_id: id.clone(),
        renewed: false,
        expires_at_secs: None,
        reason: Some(reason.into()),
    }
}

/// The blocking part: the CLI login and the page. Returns why it failed.
#[allow(clippy::too_many_arguments)]
fn drive_login(
    state: &DaemonState,
    id: &AccountId,
    label: &str,
    email: &str,
    profile: &Path,
    bin: &str,
    expires_at: Option<Expiry>,
    interactive: bool,
    browser: BrowserFactory,
    waiting: &SignIn,
) -> Result<(), String> {
    let cancelled = || state.event_log().is_closing() || waiting.cancelled();
    let client = browser();
    let who = Renewal {
        profile: &id.0,
        label,
        email,
        interactive,
        again: &|| waiting.again(),
        cancelled: &cancelled,
    };
    // Vapor Browser answers, and the profile exists, before Claude Code starts.
    login::preflight(client.as_ref(), &who).map_err(|failure| failure.reason)?;
    if cancelled() {
        return Err(login::STOPPED.into());
    }
    let mut cli = CliLogin::start(bin, profile, email)?;
    let url = cli.wait_for_url()?;
    if cancelled() {
        return Err(login::STOPPED.into());
    }
    login::drive(client.as_ref(), &mut cli, &url, &who, &mut |page| {
        waiting.show(page, || {
            tell(
                state,
                &key(id),
                content(id, label, expires_at, DaemonState::now_secs(), None),
            );
        });
    })
    .map_err(|failure| {
        if waiting.cancelled() {
            "You cancelled the sign-in.".into()
        } else {
            failure.reason
        }
    })
}

#[cfg(test)]
mod tests;
