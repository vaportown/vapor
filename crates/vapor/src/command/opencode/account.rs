// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Provider credits, connection limits, and this host's allowance are separate.

use super::{
    api::{self, Router},
    ask, benchmark_view, confirm, login,
    wallet::Wallet,
};
use std::io;
use vapor_os::secrets::openrouter::Login;
use vapor_providers::opencode::{
    allowance::{Ledger, Usd},
    request::Review,
    routing::{Catalog, Offer},
    usage::{self, Balance, Usage},
};

const CONNECT: &str = "Connect OpenRouter with vapor opencode login.";
pub(super) const NO_AUTO: &str =
    "No matching Auto models. Run vapor opencode models --all to check which IDs you can pin.";
const NO_MODELS: &str = "No eligible open-weight models. Check OpenRouter access.";
const STORE: &str = "Could not open the system password store. Unlock Keychain or install secret-tool and unlock Secret Service on Linux.";
const BUDGET: &str = "Enter a positive USD amount with up to two decimal places, or type off.";
const BALANCE_ERROR: &str = "Could not refresh the OpenRouter balance. Check your connection and review https://openrouter.ai/activity before paying.";

pub(super) fn amount(raw: &str) -> Result<Option<Usd>, String> {
    if raw == "off" {
        return Ok(None);
    }
    Usd::budget(raw).map(Some).ok_or_else(|| BUDGET.into())
}

pub(super) enum LimitChoice {
    Cancel,
    Apply(Option<Usd>),
}

fn limit_answer(prompt: &str) -> Result<Option<String>, String> {
    Ok(ask(prompt)?.filter(|reply| !reply.eq_ignore_ascii_case("q")))
}

pub(super) fn choose_limit(current: Option<Usd>) -> Result<LimitChoice, String> {
    eprintln!(
        "\nChoose a weekly allowance in USD for this computer.\nIt resets Monday at 00:00 UTC. Vapor counts OpenRouter\ncharges and any direct provider costs it reports.\nOther apps and devices can spend separately."
    );
    if let Some(limit) = current {
        eprintln!("Press Enter to keep {limit} per week.");
    }
    eprintln!("Enter an amount such as 5, or off for no limit.");
    loop {
        let Some(raw) = limit_answer("Weekly USD · q cancels")? else {
            return Ok(LimitChoice::Cancel);
        };
        if raw.is_empty() && current.is_some() {
            return Ok(LimitChoice::Apply(current));
        }
        match amount(&raw) {
            Ok(None) => {
                let Some(answer) =
                    limit_answer("Allow spending without a weekly Vapor limit? [y/N]")?
                else {
                    return Ok(LimitChoice::Cancel);
                };
                if matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") {
                    return Ok(LimitChoice::Apply(None));
                }
            }
            Ok(choice) => return Ok(LimitChoice::Apply(choice)),
            Err(message) => eprintln!("{message}"),
        }
    }
}

fn describe_benchmark(offer: &Offer) {
    eprintln!("     {}", benchmark_view::summary(offer.terminal_bench()));
}

fn label(offer: &Offer) -> String {
    offer.recommendation().map_or_else(
        || offer.id.clone(),
        |model| format!("{} · {:?}", model.name, model.tier),
    )
}

/// Keep the default ID stream in Auto order. An explicit listing can show
/// other pins without widening the picker or changing Auto's permissions.
pub(super) fn print_models(
    catalog: &Catalog,
    all: bool,
    output: &mut impl io::Write,
) -> Result<(), &'static str> {
    if catalog.offers().next().is_none() {
        return Err(NO_MODELS);
    }
    if !all && catalog.automatic().next().is_none() {
        return Err(NO_AUTO);
    }
    match write_models(catalog, all, output) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => Err("Could not print the OpenRouter model list."),
    }
}

fn write_models(catalog: &Catalog, all: bool, output: &mut impl io::Write) -> io::Result<()> {
    if !all {
        for offer in catalog.automatic() {
            writeln!(output, "{}", offer.id)?;
        }
        return Ok(());
    }
    writeln!(
        output,
        "OpenRouter · maximum steps per prompt and hold per request\n\
         Each step can cost money. Charges can exceed the hold.\n\
         You review tool requests in OpenCode.\n\
         Run vapor opencode --model ID to pin one model.\n"
    )?;
    for offer in catalog.offers() {
        let selection = if offer.recommendation().is_some() {
            "Auto or pin"
        } else {
            "Pin only"
        };
        let review = catalog.review(Some(&offer.id));
        let tools = match review {
            Review::Supervised => "edits by approval",
            Review::ReadOnly => "read-only tools",
        };
        writeln!(
            output,
            "{}\n  {selection} · {tools} · {} steps · {}",
            offer.id,
            review.steps(),
            offer.maximum.compact()
        )?;
    }
    Ok(())
}

pub(super) fn choose_model(
    catalog: &Catalog,
    mut prompt: impl FnMut(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let choices: Vec<_> = catalog.automatic().collect();
    if choices.is_empty() {
        return Err(if catalog.offers().next().is_none() {
            NO_MODELS
        } else {
            NO_AUTO
        }
        .into());
    }
    loop {
        eprintln!("OpenRouter · maximum hold per request");
        for (n, offer) in choices.iter().enumerate() {
            eprintln!(
                "  {}  {} · {}",
                n + 1,
                label(offer),
                offer.maximum.compact()
            );
            describe_benchmark(offer);
        }
        if catalog.offers().nth(choices.len()).is_some() {
            eprintln!("For other IDs, cancel and run vapor opencode models --all.");
        }
        let answer = prompt("Choose a number · v compares benchmarks · Enter cancels")?;
        if answer == "v" {
            eprint!("{}", benchmark_view::text());
            continue;
        }
        if answer.is_empty() {
            return Ok(None);
        }
        if let Some(offer) = answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| choices.get(n))
        {
            return Ok(Some(offer.id.clone()));
        }
        eprintln!("Choose a number from the list.");
    }
}

pub(super) fn print_offer(offer: &Offer) {
    eprintln!(
        "  {}\n  Up to USD {}/{} per million input/output tokens\n  Hold up to {}",
        label(offer),
        offer.input.per_million(),
        offer.output.per_million(),
        offer.maximum.compact()
    );
    describe_benchmark(offer);
}

pub(super) fn preview(catalog: &Catalog, funds: Usd) {
    use vapor_proto::missions::WorkClass;
    let choices = [
        (WorkClass::Routine, "Routine"),
        (WorkClass::Complex, "Complex"),
        (WorkClass::Taste, "Writing"),
    ]
    .map(|(kind, label)| (catalog.for_class(kind, funds), label));

    eprintln!("\nAuto · maximum hold per request");
    for offer in catalog.automatic() {
        let tasks: Vec<_> = choices
            .iter()
            .filter_map(|&(chosen, label)| (chosen == Some(offer)).then_some(label))
            .collect();
        let task = match tasks.len() {
            0 if offer.maximum > funds => "Over limit".into(),
            0 => "Also eligible".into(),
            3 => "All tasks".into(),
            _ => tasks.join(" + "),
        };
        eprintln!("  {task} · {} · {}", label(offer), offer.maximum.compact());
        describe_benchmark(offer);
    }
    eprintln!("See the test settings with vapor opencode benchmarks.");
    eprintln!("Vapor rechecks the model, price, and funds each time.");
}

fn previous_week_pending(ledger: &Ledger) -> bool {
    super::wallet::now().is_ok_and(|now| ledger.prior_week_pending(now))
}

/// Safe to show in an agent terminal. Recovery never needs a new login or a payment.
pub(super) fn review(ledger: &Ledger) -> Option<&'static str> {
    if ledger.connection.is_some()
        && ledger
            .pending
            .as_ref()
            .is_some_and(|h| h.generation.is_some())
    {
        return Some(
            "In a personal terminal, run vapor opencode usage when the request finishes.\nIf the hold remains, check https://openrouter.ai/activity before running vapor opencode resolve.",
        );
    }
    manual_review(ledger)
}

fn manual_review(ledger: &Ledger) -> Option<&'static str> {
    if ledger.pending.is_some() {
        return Some(
            "Vapor has no receipt for an OpenRouter request. Check https://openrouter.ai/activity before running vapor opencode resolve in a personal terminal.",
        );
    }
    ledger.paused.then_some(
        "A charge exceeded its hold. Check https://openrouter.ai/activity before running vapor opencode resolve in a personal terminal.",
    )
}

pub(super) fn print_ledger(ledger: &Ledger) {
    print_amounts(ledger);
    if let Some(message) = review(ledger) {
        eprintln!("{message}");
    }
}

fn print_amounts(ledger: &Ledger) {
    let period = if previous_week_pending(ledger) {
        "prior week"
    } else {
        "this week"
    };
    let limit = ledger.limit.map_or_else(|| "off".into(), |v| v.to_string());
    eprintln!(
        "Vapor {period} · {} counted · weekly limit {limit}",
        ledger.spent.compact()
    );
    if let Some(last) = &ledger.last {
        let kind = if last.estimated {
            "counted estimate"
        } else {
            "last charge"
        };
        eprintln!("{} · {kind} {}", last.model, last.charge.compact());
    }
    if let Some(h) = &ledger.pending {
        eprintln!("{} · {} held", h.model, h.maximum.compact());
    }
}

pub(super) fn print_usage(stats: Usage, balance: Option<Balance>, ledger: &Ledger) {
    if let Some(b) = balance {
        eprintln!("OpenRouter balance · {}", b.purchased);
        if let Some(grant) = b.grants {
            eprintln!("Separate grants · {grant} · restrictions may apply");
        }
    } else {
        eprintln!("OpenRouter balance unavailable to this connection.");
    }
    // Show the separate meter when the connection and this computer
    // disagree, or when some of the spend went to a linked provider.
    if stats.weekly != ledger.spent
        || stats.external_weekly != Usd::ZERO
        || previous_week_pending(ledger)
    {
        eprintln!(
            "OpenRouter connection this week · {}",
            stats.weekly.compact()
        );
    }
    if stats.external_weekly != Usd::ZERO {
        eprintln!(
            "  Includes {} billed directly by providers.",
            stats.external_weekly.compact()
        );
    }
    if let Some(cap) = stats.remaining {
        eprintln!("OpenRouter spending limits · {cap} left");
    }
    print_ledger(ledger);
    if !previous_week_pending(ledger)
        && let Some(left) = ledger.remaining(stats.weekly)
    {
        eprintln!(
            "Allowance left · {} · resets Monday 00:00 UTC",
            left.compact()
        );
    }
}

/// The suggested action is always interactive. Adding credit cannot resolve
/// a missing receipt, a provider cap, or the person's weekly allowance.
#[derive(PartialEq, Eq, Debug)]
pub(super) enum Next {
    Auto,
    Fund,
    Review,
    Refresh,
}

impl Next {
    fn suggest(ledger: &Ledger, stats: Usage, balance: Option<Balance>) -> Self {
        if ledger.pending.is_some() || ledger.paused {
            Self::Review
        } else if stats.remaining == Some(Usd::ZERO)
            || ledger.remaining(stats.weekly) == Some(Usd::ZERO)
        {
            Self::Refresh
        } else if balance.is_some_and(|b| b.purchased == Usd::ZERO) {
            Self::Fund
        } else {
            Self::Auto
        }
    }
}

pub(super) struct Account {
    pub wallet: Wallet,
    pub router: Router,
}

impl Account {
    pub(super) fn load(&self) -> Result<Option<Login>, String> {
        let state = self.wallet.snapshot()?;
        let Some(id) = &state.connection else {
            return Ok(None);
        };
        let login = Login::load()
            .map_err(|_| STORE)?
            .filter(|l| l.id() == id)
            .ok_or_else(|| manual_review(&state).unwrap_or(CONNECT))?;
        Ok(Some(login))
    }

    pub(super) async fn login_or_connect(&self) -> Result<Option<Login>, String> {
        match self.load()? {
            Some(login) => Ok(Some(login)),
            None => self.connect().await,
        }
    }

    pub(super) async fn connect(&self) -> Result<Option<Login>, String> {
        let _lock = self.wallet.exclusive()?;
        let state = self.wallet.snapshot()?;
        if let Some(message) = review(&state) {
            return Err(message.into());
        }
        if state.connection.is_some() && !confirm("Replace the saved OpenRouter sign-in? [y/N]")? {
            return Ok(None);
        }
        let LimitChoice::Apply(limit) = choose_limit(state.limit)? else {
            return Ok(None);
        };
        eprintln!(
            "Vapor saves this connection in the system password store.\nOpenRouter handles sign-in, credits, and charges."
        );
        if !confirm("Open OpenRouter in your browser? [y/N]")? {
            return Ok(None);
        }
        if !Login::store_installed() {
            return Err(STORE.into());
        }
        let login = login::connect(self.router).await?;
        login.save().map_err(|_| {
            format!("{STORE} Review the new connection at https://openrouter.ai/settings/keys.")
        })?;
        self.wallet.update(|ledger| {
            ledger.connection = Some(login.id().into());
            ledger.limit = limit;
            Ok(())
        })?;
        eprintln!("Connected to OpenRouter.");
        Ok(Some(login))
    }

    pub(super) fn logout(&self) -> Result<(), String> {
        let _exclusive = self.wallet.exclusive()?;
        self.wallet.update(|state| {
            state.connection = None;
            Ok(())
        })?;
        Login::forget()
            .map_err(|_| format!("{STORE} Routing is disabled. Retry vapor opencode logout."))?;
        eprintln!(
            "Disconnected on this computer. Revoke the Vapor connection at https://openrouter.ai/settings/keys."
        );
        Ok(())
    }

    pub(super) fn set_budget(&self, limit: Option<Usd>) -> Result<(), String> {
        let _exclusive = self.wallet.exclusive()?;
        self.wallet.update(|ledger| {
            ledger.limit = limit;
            Ok(())
        })?;
        print_ledger(&self.wallet.read()?);
        Ok(())
    }

    pub(super) async fn status(&self, login: &Login) -> Result<Next, String> {
        let current = self.wallet.read()?;
        if current.connection.as_deref() != Some(login.id()) {
            return Err(manual_review(&current).unwrap_or(CONNECT).into());
        }
        if let Some(h) = current.pending.as_ref()
            && let Some(id) = &h.generation
            && let Ok(_lock) = self.wallet.exclusive()
            && self.wallet.read()?.pending == current.pending
            && let Ok(receipt) = self.router.generation(login, id).await
            && let Some(charge) = usage::recovery_charge(
                &receipt,
                id,
                &h.model,
                h.canonical.as_deref().unwrap_or(&h.model),
            )
        {
            self.wallet
                .update(|ledger| ledger.settle(h.number, charge, false))?;
        }
        let ledger = self.wallet.read()?;
        let (stats, balance) = tokio::join!(self.router.usage(login), self.router.balance(login));
        // A refused refresh can suggest login or checkout. Both remain
        // blocked until the person has reviewed the outstanding charge.
        if (stats.is_err() || balance.is_err())
            && let Some(message) = manual_review(&ledger)
        {
            print_amounts(&ledger);
            return Err(format!("Could not refresh OpenRouter usage. {message}"));
        }
        let stats = match stats {
            Ok(stats) => stats,
            Err(message) => {
                print_ledger(&ledger);
                return Err(message.into());
            }
        };
        print_usage(stats, balance.as_ref().ok().copied().flatten(), &ledger);
        if review(&ledger).is_none() {
            eprintln!("Review charges at https://openrouter.ai/activity");
        }
        Ok(Next::suggest(&ledger, stats, balance?))
    }

    pub(super) async fn credits(
        &self,
        login: &Login,
        open: impl FnOnce() -> Result<(), String>,
    ) -> Result<Next, String> {
        // A browser handoff can outlive the balance check. Keep the same
        // connection and a single checkout until the person returns.
        let _lock = self.wallet.exclusive()?;
        let state = self.wallet.read()?;
        if let Some(message) = review(&state) {
            return Err(message.into());
        }
        if state.connection.as_deref() != Some(login.id()) {
            return Err(CONNECT.into());
        }
        match self.router.balance(login).await {
            Ok(Some(balance)) => {
                eprintln!("OpenRouter balance before checkout · {}", balance.purchased)
            }
            Ok(None) => eprintln!("OpenRouter balance unavailable to this connection."),
            Err(api::DENIED) => return Err(api::DENIED.into()),
            Err(_) => return Err(BALANCE_ERROR.into()),
        }
        open()?;
        eprintln!("Refreshing balance. Payments can take time to appear.");
        self.status(login).await
    }

    pub(super) fn resolve(&self) -> Result<(), String> {
        let _lock = self.wallet.exclusive()?;
        let state = self.wallet.read()?;
        print_ledger(&state);
        if let Some(h) = state.pending {
            if confirm(&format!(
                "Count the full hold of {} toward the request’s week? This will not make a payment. [y/N]",
                h.maximum.compact()
            ))? {
                self.wallet
                    .update(|ledger| ledger.settle(h.number, h.maximum, true))?;
                print_ledger(&self.wallet.read()?);
            }
        } else if state.paused
            && confirm("Resume after reviewing the charge above the estimate? [y/N]")?
        {
            self.wallet.update(|ledger| {
                ledger.paused = false;
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_suggests_funding_to_clear_a_spending_cap_or_an_interruption() {
        let mut ledger = Ledger::default();
        let empty = Some(Balance {
            purchased: Usd::ZERO,
            grants: None,
        });
        let mut usage = Usage {
            weekly: Usd::ZERO,
            external_weekly: Usd::ZERO,
            remaining: None,
        };
        assert_eq!(Next::suggest(&ledger, usage, None), Next::Auto);
        assert_eq!(Next::suggest(&ledger, usage, empty), Next::Fund);
        usage.remaining = Some(Usd::ZERO);
        assert_eq!(Next::suggest(&ledger, usage, empty), Next::Refresh);
        usage.remaining = None;
        ledger.limit = Usd::budget("1");
        usage.weekly = ledger.limit.unwrap();
        assert_eq!(Next::suggest(&ledger, usage, empty), Next::Refresh);
        ledger.paused = true;
        assert_eq!(Next::suggest(&ledger, usage, empty), Next::Review);
    }
}
