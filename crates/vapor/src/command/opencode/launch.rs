// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Paid starts from the prompt. A quote describes one launch. Only the
//! person's Enter creates an opening, and only the first pane can claim it.

use super::{
    Account, Cloud, Conversation, LaunchFlags, Profile, Router, Running, SessionPolicy, Target,
    assist, broker, effective_cloud_policy, profile_path, resolve_policy, wallet,
};
use sha2::{Digest, Sha256};
use std::path::Path;
use vapor_home::openrouter::launch::{Charge, Check, Preview, Quote, Selection};
use vapor_os::{
    private_file,
    secrets::{self, openrouter::Login},
};
use vapor_proto::{TaskRecord, home::OpenRouterReview};
use vapor_providers::{
    host_identity,
    mission_receipts::OpenCodeClaim,
    opencode::{
        allowance::Ledger,
        request::Review,
        routing::{Catalog, Offer},
        usage::{Balance, Usage},
    },
};

const CHANGED: &str = "The OpenRouter terms or folder changed. Review the draft again.";
const INSTALL: &str = "Run vapor opencode install, then retry this draft.";

/// The CLI picker and the draft check the same current catalog and limits.
pub(super) struct Offers {
    pub catalog: Catalog,
    raw: Catalog,
    pub usage: Usage,
    pub balance: Option<Balance>,
}

impl Offers {
    pub(super) async fn load(
        account: &Account,
        login: &Login,
        zdr: bool,
    ) -> Result<Self, &'static str> {
        let router = account.router;
        let ((catalog, raw), usage, balance) = tokio::try_join!(
            router.catalog_with_raw(login, zdr),
            router.usage(login),
            router.balance(login)
        )?;
        Ok(Self {
            catalog,
            raw,
            usage,
            balance,
        })
    }

    pub(super) fn offer(&self, id: &str) -> Result<&Offer, &'static str> {
        self.catalog.get(id).ok_or_else(|| {
            if self.raw.get(id).is_some() {
                "That model has no OpenRouter Zero Data Retention endpoint. Pass --no-zdr to allow providers that may retain prompts."
            } else {
                "That model is unavailable. Run vapor opencode models --all to search eligible IDs."
            }
        })
    }

    pub(super) fn check_funds(&self, offer: &Offer, ledger: &Ledger) -> Result<(), &'static str> {
        let minimum = offer.maximum;
        if minimum <= broker::available(ledger, self.usage, self.balance) {
            Ok(())
        } else if ledger
            .remaining(self.usage.weekly)
            .is_some_and(|v| v < minimum)
        {
            Err(
                "The hold exceeds this week’s allowance. Choose a lower-cost model or wait for the reset.",
            )
        } else if self.usage.remaining.is_some_and(|v| v < minimum) {
            Err("The hold exceeds an OpenRouter spending limit. Review the limit on OpenRouter.")
        } else {
            Err(
                "The hold exceeds the OpenRouter balance. Run vapor opencode credits or choose a lower-cost model.",
            )
        }
    }

    pub(super) fn quote(
        &self,
        selection: &Selection,
        ledger: &Ledger,
        policy: SessionPolicy,
    ) -> Result<Quote, &'static str> {
        let offer = self.offer(selection.model.as_str())?;
        if selection.fallback && (!ledger.may_fallback() || !offer.allows_fallback()) {
            return Err(
                "Paid fallback needs an active weekly allowance and the reviewed Mistral 5 Flash rates.",
            );
        }
        self.check_funds(offer, ledger)?;
        let tools = self.catalog.review(&offer.id);
        let automation = policy.automation;
        let steps = tools.steps_with(automation);
        let read_only = tools == Review::ReadOnly;
        // Compare exact amounts and identity. A formatted price, a family
        // name, and a path can each stay the same when their meaning changes.
        let terms = revision(&(
            ledger.connection.as_ref().ok_or(CHANGED)?,
            ledger.limit,
            (&selection.folder, directory(Path::new(&selection.folder))?),
            (
                &offer.id,
                &offer.canonical,
                offer.input,
                offer.output,
                offer.maximum,
            ),
            (offer.context, offer.max_output, offer.zdr, offer.strict_zdr),
            (
                policy.approval_mode.as_str(),
                read_only,
                automation.auto_approve,
                // A quote issued before paid retries must be reviewed again.
                ("allow one paid retry per step", automation.continue_turns),
                steps,
            ),
        ));
        Ok(Quote {
            review: OpenRouterReview {
                fallback: selection.fallback,
                model: selection.model.clone(),
                permissions: crate::command::permission_mode(policy.approval_mode),
                continue_turns: automation.continue_turns,
                terms,
            },
            input_per_million: offer.input.per_million_compact(),
            output_per_million: offer.output.per_million_compact(),
            hold: offer.maximum.compact(),
            weekly_left: ledger.remaining(self.usage.weekly).map(|v| v.compact()),
            strict_zdr: offer.strict_zdr,
            read_only,
            steps,
        })
    }
}

fn revision(value: &impl serde::Serialize) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(value).expect("serializable OpenRouter terms")).into()
}

fn directory(folder: &Path) -> Result<(u64, u64), &'static str> {
    folder
        .metadata()
        .ok()
        .filter(|m| folder.is_absolute() && m.is_dir())
        .and_then(|m| private_file::directory_identity(&m))
        .ok_or(CHANGED)
}

/// A live hold is never offered for settlement. Try for a final receipt
/// before showing or applying any estimate, even when a review was open.
pub(super) async fn blocker(
    account: &Account,
    login: &Login,
    resolve: Option<[u8; 32]>,
) -> Result<Option<Preview>, String> {
    if account.wallet.busy()? {
        return Ok(Some(Preview::Busy));
    }
    account.reconcile(login).await?;
    let _exclusive = match account.wallet.exclusive() {
        Ok(lock) => lock,
        Err(wallet::BUSY) => return Ok(Some(Preview::Busy)),
        Err(error) => return Err(error.into()),
    };
    let ledger = account.wallet.snapshot()?;
    if ledger.connection.as_deref() != Some(login.id()) {
        return Err(CHANGED.into());
    }
    let charge = if let Some(hold) = &ledger.pending {
        Some(Charge::MissingReceipt {
            model: hold.model.clone(),
            hold: hold.maximum.compact(),
            prior_week: ledger.prior_week_pending(wallet::now()?),
        })
    } else if ledger.paused {
        let last = ledger
            .last
            .as_ref()
            .ok_or("Check the previous charge with vapor opencode usage.")?;
        Some(Charge::Overrun {
            model: last.model.clone(),
            charge: last.charge.compact(),
        })
    } else {
        None
    };
    if let Some(answer) = resolve {
        if charge.is_none() || answer != revision(&ledger) {
            return Err("The charge changed. Check it again.".into());
        }
        account.resolve_seen(&ledger)?;
        return Ok(None);
    }
    Ok(charge.map(|charge| Preview::Resolve {
        charge,
        revision: revision(&ledger),
    }))
}

type Lookup = fn() -> std::io::Result<Option<Login>>;

#[cfg(test)]
#[test]
fn only_a_person_can_open_the_password_store_to_check_a_draft() {
    let root = tempfile::tempdir().unwrap();
    let wallet = wallet::Wallet(root.path().into());
    const ID: &str = "0123456789abcdef0123456789abcdef";
    wallet
        .update(|ledger| {
            ledger.connection = Some(ID.into());
            Ok(())
        })
        .unwrap();
    let account = Account {
        wallet,
        router: Router::OpenRouter,
    };
    let silent: Lookup = || Err(std::io::ErrorKind::Unsupported.into());
    let interactive: Lookup = || Login::new(ID, b"synthetic-credential").map(Some);
    let refused = login_for(&account, Check::Preview, silent, interactive)
        .err()
        .unwrap();
    assert!(refused.contains("Enter"));
    for check in [Check::Refresh, Check::Resolve([1; 32])] {
        assert_eq!(
            login_for(&account, check, silent, interactive)
                .unwrap()
                .id(),
            ID
        );
    }
}

fn login_for(
    account: &Account,
    check: Check,
    background: Lookup,
    person: Lookup,
) -> Result<Login, String> {
    // Linux's secret-tool can ask to unlock the collection. A restored draft,
    // a new project match, or a feed update must never open that dialog.
    let lookup = match check {
        Check::Preview => background,
        Check::Refresh | Check::Resolve(_) => person,
    };
    account
        .load_with(lookup)?
        .ok_or_else(|| "OpenRouter is disconnected. Run vapor opencode login.".into())
}

pub(super) fn connected(check: Check) -> Result<(Account, Login), String> {
    connected_with(check, Login::load_unattended)
}

pub(super) fn for_handoff() -> Result<(Account, Login), String> {
    connected_with(Check::Preview, Login::load_for_fallback)
}

fn connected_with(check: Check, silent: Lookup) -> Result<(Account, Login), String> {
    crate::client::require_person_context("OpenCode")?;
    vapor_providers::connections::allow_subscriptions()?;
    let _ = secrets::protect_process();
    let account = Account {
        wallet: assist::inspect_wallet(&profile_path()?)?,
        router: Router::OpenRouter,
    };
    let login = login_for(&account, check, silent, Login::load)?;
    Ok((account, login))
}

pub(super) fn current(
    offers: &Offers,
    account: &Account,
    login: &Login,
    selection: &Selection,
    limits: Option<&serde_json::Value>,
) -> Result<(Quote, SessionPolicy), String> {
    let ledger = account.wallet.snapshot()?;
    broker::ready(&ledger, login.id())?;
    let policy = resolve_policy(
        vapor_os::paths::local_client_home().as_deref(),
        |key| std::env::var(key).ok(),
        LaunchFlags::default(),
        limits,
    );
    let offer = offers.offer(selection.model.as_str())?;
    let policy = effective_cloud_policy(policy, offer, false);
    Ok((offers.quote(selection, &ledger, policy)?, policy))
}

pub(crate) async fn prepare(selection: Selection, check: Check) -> Result<Preview, String> {
    let (account, login) = connected(check)?;
    let resolve = match check {
        Check::Resolve(revision) => Some(revision),
        Check::Preview | Check::Refresh => None,
    };
    if let Some(stop) = blocker(&account, &login, resolve).await? {
        return Ok(stop);
    }
    let release = super::install::release()?;
    release
        .managed(&account.wallet.0)
        .or_else(|| release.on_path(&std::env::var_os("PATH").unwrap_or_default()))
        .ok_or(INSTALL)?;
    let offers = Offers::load(&account, &login, true).await?;
    let (quote, _) = current(&offers, &account, &login, &selection, None)?;
    Ok(Preview::Ready(quote))
}

pub(super) fn installed(root: &Path) -> Result<Profile, String> {
    super::profile(root, super::MissingBinary::Stop)?.ok_or_else(|| INSTALL.into())
}

/// Runs on the screen's request thread before it asks Rex for a pane.
/// Any refusal here restores the original field, including folded pastes.
pub(crate) async fn recheck(folder: &str, review: &OpenRouterReview) -> Result<(), String> {
    let selection = Selection {
        fallback: review.fallback,
        folder: folder.into(),
        model: review.model.clone(),
    };
    match prepare(selection, Check::Refresh).await? {
        Preview::Ready(quote) if quote.review == *review => Ok(()),
        Preview::Busy => Err(wallet::BUSY.into()),
        _ => Err(CHANGED.into()),
    }
}

/// Re-read the terms in the actual pane. This path never connects a new
/// account, opens a picker, installs a release, or answers a question.
pub(super) async fn start(
    home: &Path,
    task: &TaskRecord,
    claim: &OpenCodeClaim,
    conversation: Conversation,
) -> Result<Running, String> {
    super::require_terminal()?;
    let (account, login) = connected(Check::Refresh)?;
    start_with(home, task, claim, conversation, account, login).await
}

pub(super) async fn start_with(
    home: &Path,
    task: &TaskRecord,
    claim: &OpenCodeClaim,
    conversation: Conversation,
    account: Account,
    login: Login,
) -> Result<Running, String> {
    if conversation.prompt.as_ref() != Some(&task.prompt) {
        return Err(CHANGED.into());
    }
    let model = vapor_proto::dispatch::Started::of(task)
        .and_then(|s| s.release)
        .ok_or(CHANGED)?
        .try_into()?;
    let selection = Selection {
        fallback: task
            .facets
            .get(vapor_providers::session_options::FACET)
            .and_then(|options| options["paid_fallback"].as_bool())
            .unwrap_or(false),
        folder: task.cwd.clone(),
        model,
    };
    let mut profile = installed(&account.wallet.0)?;
    profile.conversation = Some(conversation);
    let offers = Offers::load(&account, &login, true).await?;
    let (quote, policy) = current(
        &offers,
        &account,
        &login,
        &selection,
        task.facets.get(vapor_providers::session_options::FACET),
    )?;
    let cwd = std::env::current_dir().map_err(|_| CHANGED)?;
    if directory(&cwd)? != directory(Path::new(&task.cwd))?
        || task.host_id.is_none()
        || task.host_id != host_identity::load_host_id(home)
        || !claim.matches(task, &quote.review, wallet::now()?)
    {
        return Err(CHANGED.into());
    }
    crate::command::check_project(task)?;
    let fallback = selection
        .fallback
        .then(|| super::fallback::limits(home, None));
    if let Some(check) = &fallback {
        check().await?;
    }
    let target = Target::Cloud(Cloud {
        fallback,
        router: account.router,
        wallet: account.wallet,
        login,
        catalog: offers.catalog,
        model: selection.model.as_str().into(),
        // [prompt.start] Home reviewed only the one offer bound to the receipt.
        switches: Vec::new(),
        zdr: true,
    });
    vapor_os::process::adopt_orphans();
    broker::start(home, profile, target, policy).await
}
