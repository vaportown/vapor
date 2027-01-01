// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [limit.other-client] A paid continuation uses a new OpenCode conversation in
//! the same terminal. The original client keeps the terminal until the
//! selected model has loaded and both the limit and the input are current.

use super::{Account, Cloud, Conversation, Target, broker, launch, saved_settings, task, wallet};
use crate::approvals::ApprovalMode;
use crate::client::VaporClient;
use futures_util::future::BoxFuture;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use vapor_home::openrouter::launch::Selection;
use vapor_os::secrets::openrouter::Login;
use vapor_proto::{AccountId, AccountRecord, HandoffBundle, HostId, ProviderKind};
use vapor_providers::{
    at_limit, host_identity, model_cache, opencode::routing::MISTRAL_FLASH, stage,
};

const CHANGED: &str = "Check the subscriptions and paid fallback settings again.";

pub(crate) struct Request {
    pub origin: AccountId,
    pub cwd: String,
    pub provider: ProviderKind,
    pub transcript: PathBuf,
    pub dir: PathBuf,
    pub previous: Option<HandoffBundle>,
    pub permissions: ApprovalMode,
}

pub(crate) struct Ready {
    server: broker::Prepared,
    native: String,
    folder: String,
    client: VaporClient,
    home: PathBuf,
    // Keep the file for this conversation. Dropping an uncommitted
    // preparation removes the handoff without sending the prompt.
    handoff: stage::OpenCodeHandoff,
}

impl Ready {
    pub(crate) fn handoff_current(&self) -> bool {
        self.handoff.unchanged()
    }

    pub(crate) fn live(&mut self) -> bool {
        self.server.live()
    }

    pub(crate) async fn run(self) -> Result<i32, String> {
        let running = self.server.attach(&self.home)?;
        task::follow_personal(
            &self.home,
            self.folder,
            self.client,
            self.native,
            running,
            task::FirstTurn::Handoff(self.handoff.path()),
        )
        .await
    }
}

/// Use the same local catalogs as Home, including private Antigravity logins.
pub(crate) fn exhausted(
    accounts: &[AccountRecord],
    here: Option<&HostId>,
    origin: Option<&AccountId>,
    now: u64,
) -> bool {
    let local = model_cache::local_catalogs(accounts, here, &host_identity::local_hostname());
    origin.is_none_or(|id| {
        local
            .iter()
            .any(|a| a.id == *id && !a.is_separate() && !vapor_core::ranking::per_token(a))
    }) && at_limit::subscriptions_exhausted(local, now)
}

/// [limit.other-client] The same live check runs at launch and before the
/// first billable request, even if loading OpenCode takes a while.
pub(super) type Limits =
    Arc<dyn Fn() -> BoxFuture<'static, Result<VaporClient, String>> + Send + Sync>;

pub(super) fn limits(home: &Path, origin: Option<AccountId>) -> Limits {
    let home = home.to_owned();
    Arc::new(move || {
        let home = home.clone();
        let origin = origin.clone();
        Box::pin(async move {
            let client = VaporClient::local_from_env()?;
            recheck(&home, &client, origin.as_ref()).await?;
            Ok(client)
        })
    })
}

// The fallback file for a disconnected daemon may omit a new login.
// Require the local daemon itself to confirm all three limits.
async fn recheck(
    home: &Path,
    client: &VaporClient,
    origin: Option<&AccountId>,
) -> Result<(), String> {
    let saved = saved_settings(Some(home));
    if saved.switch_logins == Some(false)
        || saved.other_clients == Some(false)
        || origin.is_some() && saved.continue_turns == Some(false)
        || client.session_access_endpoint().is_none()
    {
        return Err(CHANGED.into());
    }
    let pool = client.snapshot_for_cleanup().await?;
    let here = host_identity::load_host_id(home);
    if !exhausted(&pool.accounts, here.as_ref(), origin, wallet::now()?) {
        return Err(CHANGED.into());
    }
    Ok(())
}

pub(crate) async fn prepare(request: Request) -> Result<Ready, String> {
    super::require_terminal()?;
    let home = super::home()?;
    // Check consent before even looking up the saved connection.
    let wallet = wallet::Wallet::for_home(&home)?;
    if !wallet.snapshot()?.may_fallback() || wallet.busy()? {
        return Err(CHANGED.into());
    }
    let (account, login) = launch::for_handoff()?;
    let confirm = limits(&home, Some(request.origin.clone()));
    prepare_with(request, &home, account, login, confirm).await
}

pub(super) async fn prepare_with(
    request: Request,
    home: &Path,
    account: Account,
    login: Login,
    confirm_limits: Limits,
) -> Result<Ready, String> {
    let cwd = Path::new(&request.cwd);
    if !cwd.is_absolute() || std::env::current_dir().ok().as_deref() != Some(cwd) {
        return Err(CHANGED.into());
    }
    let checkout = vapor_os::paths::checkout_identity(cwd);
    crate::command::connection_session::check_unbound(home, None, &[])?;
    let seen = account.wallet.snapshot()?;
    if !seen.may_fallback() || account.wallet.busy()? {
        return Err(CHANGED.into());
    }
    let mut profile = launch::installed(&account.wallet.0)?;
    let selection = Selection {
        folder: request.cwd.clone(),
        fallback: true,
        model: MISTRAL_FLASH.id.to_owned().try_into()?,
    };
    let limits = serde_json::json!({"permissions":request.permissions.as_str(),"retries":true});
    let offers = launch::Offers::load(&account, &login, true).await?;
    let (quote, policy) = launch::current(&offers, &account, &login, &selection, Some(&limits))?;
    if !policy.automation.continue_turns {
        return Err(CHANGED.into());
    }
    let handoff = tokio::task::spawn_blocking(move || {
        stage::opencode_handoff(
            request.provider,
            &request.dir,
            &request.transcript,
            request.previous.as_ref(),
        )
    })
    .await
    .ok()
    .flatten()
    .ok_or(CHANGED)?;
    let native = task::new_conversation();
    profile.conversation = Some(Conversation {
        id: native.clone(),
        resumed: false,
        mission: false,
        prompt: Some(handoff.prompt(&request.cwd)),
    });
    let target = Target::Cloud(Cloud {
        fallback: Some(confirm_limits.clone()),
        router: account.router,
        wallet: account.wallet.clone(),
        login,
        catalog: offers.catalog.clone(),
        model: MISTRAL_FLASH.id.into(),
        switches: Vec::new(),
        zdr: true,
    });
    let server = broker::prepare(home, profile, target, policy).await?;
    let client = confirm_limits().await?;
    crate::command::connection_session::check_unbound(home, None, &[])?;
    let latest = account.wallet.snapshot()?;
    if checkout != vapor_os::paths::checkout_identity(cwd)
        || latest.settings() != seen.settings()
        || super::resolve_policy(
            Some(home),
            |key| std::env::var(key).ok(),
            super::LaunchFlags::default(),
            Some(&limits),
        ) != policy
        || offers.quote(&selection, &latest, policy)?.review != quote.review
    {
        return Err(CHANGED.into());
    }
    Ok(Ready {
        server,
        native,
        folder: request.cwd,
        client,
        home: home.to_owned(),
        handoff,
    })
}

// [limit.other-client] A private login can recover between preparing a
// fallback and sending the first request that would charge the person.
#[test]
fn paid_fallback_checks_private_antigravity_before_spending() {
    use vapor_proto::{
        AGY_PROFILE, AccountReadiness, AgyProfile, BasisPoints, QuotaWindow, UsageSnapshot,
    };

    let now = 100;
    let here = HostId("installation".into());
    let full = |name: &str, provider| AccountRecord {
        id: AccountId(name.into()),
        provider,
        label: name.into(),
        config_dir: Some(format!("/profiles/{name}")),
        host_id: Some(here.clone()),
        pinned_host: Some(here.clone()),
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: now,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 86_400),
                window_secs: 604_800,
            }),
            ..Default::default()
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: false,
        facets: Default::default(),
    };
    let mut rows = vec![
        full("claude:a", ProviderKind::Claude),
        full("codex:b", ProviderKind::Codex),
        full("agy:c", ProviderKind::Antigravity),
    ];
    let check = |rows: &[AccountRecord]| exhausted(rows, Some(&here), Some(&rows[0].id), now);
    assert!(check(&rows));
    let mut profile = full("agy:d", ProviderKind::Antigravity);
    profile.facets.insert(
        AGY_PROFILE.into(),
        serde_json::json!({"email":"private@example.org","version":AgyProfile::VERSION}),
    );
    rows.push(profile);
    assert!(exhausted(&rows, Some(&here), Some(&rows[3].id), now));
    rows[3]
        .usage
        .as_mut()
        .unwrap()
        .weekly
        .as_mut()
        .unwrap()
        .used = BasisPoints(500);
    assert!(!check(&rows));
    rows[3].usage = None;
    assert!(!check(&rows));
}
