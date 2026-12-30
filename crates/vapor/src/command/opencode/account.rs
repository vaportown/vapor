// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Provider credits, connection limits, and this host's allowance are separate.

use super::{
    api::{self, Router},
    ask, confirm, login,
    wallet::Wallet,
};
use std::io;
use vapor_home::openrouter;
use vapor_os::secrets::openrouter::Login;
use vapor_providers::opencode::{
    allowance::{Ledger, Usd},
    routing::{Catalog, Offer},
    search::{RankedOffer, SearchFilter, SearchSignals},
    usage::{self, Balance, Usage},
};

const CONNECT: &str = "Connect OpenRouter with vapor opencode login.";
pub(super) const NONE_SUGGESTED: &str = "No suggested model is available. Run vapor opencode models --all to see available OpenRouter IDs.";
const NO_MODELS: &str = "No eligible OpenRouter models. Check OpenRouter access or pass --no-zdr.";
const SEARCH: &str = "Try a model name, effort:high, or persistent. Vapor skips models when it can’t bound the cost.";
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
    let suggested = current.or_else(|| Usd::budget(vapor_proto::home::SUGGESTED_WEEKLY_USD));
    if let Some(limit) = current {
        eprintln!("Press Enter to keep {limit} per week.");
    } else if let Some(limit) = suggested {
        eprintln!("Press Enter to use the suggested {limit} per week.");
    }
    eprintln!("Enter a USD amount, or off for no limit. Off disables paid fallback.");
    loop {
        let Some(raw) = limit_answer("Weekly USD · q cancels")? else {
            return Ok(LimitChoice::Cancel);
        };
        if raw.is_empty() && suggested.is_some() {
            return Ok(LimitChoice::Apply(suggested));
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

fn label(offer: &Offer) -> String {
    offer
        .reviewed()
        .map_or_else(|| offer.id.clone(), |model| model.name.to_owned())
}

fn price(offer: &Offer) -> String {
    format!(
        "{}/{}/M",
        offer.input.per_million_compact(),
        offer.output.per_million_compact()
    )
}

fn format_tags(item: &RankedOffer<'_>) -> String {
    let mut parts = Vec::new();
    if let Some(reviewed) = item.reviewed {
        parts.push(reviewed.tier.label().to_owned());
    }
    parts.push(price(item.offer));
    if item.offer.zdr {
        parts.push(if item.offer.strict_zdr {
            "ZDR".into()
        } else {
            "ZDR*".into()
        });
    } else if item.offer.zdr_endpoints > 0 {
        parts.push("ZDR-avail".into());
    }
    if let Some(rank) = item.programming_rank {
        parts.push(format!("#{rank} coding"));
    } else if item.offer.zdr_endpoints > 0 {
        let unit = if item.offer.zdr_endpoints == 1 {
            "host"
        } else {
            "hosts"
        };
        parts.push(format!("{} {unit}", item.offer.zdr_endpoints));
    }
    if let Some(bench) = item.benchmark {
        parts.push(bench.label());
    }
    let reasoning = &item.offer.reasoning;
    if !reasoning.efforts.is_empty() {
        parts.push(format!("OpenRouter effort {}", reasoning.efforts.join("/")));
    }
    if reasoning.persistent {
        parts.push("OpenRouter persistent".into());
    }
    parts.join(" · ")
}

/// Without query or filter flags, lists Vapor's curated suggested OpenRouter
/// models. With a query or filter flags (`--all`, `--max-price`, `--min-bench`,
/// `--open-weight`, `--no-zdr`), searches across eligible OpenRouter models.
pub(super) fn print_models(
    catalog: &Catalog,
    signals: &SearchSignals,
    filter: &SearchFilter,
    output: &mut impl io::Write,
) -> Result<(), &'static str> {
    if catalog.offers().next().is_none() {
        return Err(NO_MODELS);
    }
    if !filter.has_narrowing_overrides() && catalog.reviewed().next().is_none() {
        return Err(NONE_SUGGESTED);
    }
    match write_models(catalog, signals, filter, output) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(_) => Err("Could not print the OpenRouter model list."),
    }
}

fn write_models(
    catalog: &Catalog,
    signals: &SearchSignals,
    filter: &SearchFilter,
    output: &mut impl io::Write,
) -> io::Result<()> {
    if !filter.has_narrowing_overrides() {
        writeln!(
            output,
            "Suggested OpenRouter models · ZDR enabled by default\n\
             Search OpenRouter: vapor opencode models <query>\n  {SEARCH}\n\
             Filters: --max-price USD|off · --min-bench N · --open-weight · --no-zdr · --all\n"
        )?;
        for offer in catalog.reviewed() {
            let item = RankedOffer {
                offer,
                reviewed: offer.reviewed(),
                programming_rank: signals.programming.get(&offer.id).copied(),
                benchmark: signals.benchmarks.for_model(&offer.id),
            };
            let note = item.reviewed.map(|r| r.note).unwrap_or("");
            writeln!(
                output,
                "{}\n  {} · {} · hold {}",
                offer.id,
                note,
                format_tags(&item),
                offer.maximum.compact()
            )?;
        }
        return Ok(());
    }
    let result = filter.search(catalog, signals);
    let mode = if filter.unrestricted {
        "all eligible models"
    } else {
        "filtered by active traffic, benchmarks, and price"
    };
    let zdr_label = if filter.zdr_only { "ZDR on" } else { "ZDR off" };
    let hint = if result.matches.is_empty() {
        SEARCH
    } else {
        "Run vapor opencode --model ID to start one."
    };
    writeln!(
        output,
        "OpenRouter ({zdr_label} · {mode}) · {} match{}\n\
         {hint}\n",
        result.matches.len(),
        if result.matches.len() == 1 { "" } else { "es" }
    )?;
    if let Some(notice) = result.exact_notice {
        writeln!(output, "{notice}")?;
    }
    for item in &result.matches {
        writeln!(
            output,
            "{}\n  {} · hold {}",
            item.offer.id,
            format_tags(item),
            item.offer.maximum.compact()
        )?;
    }
    if result.hidden_by_defaults > 0 {
        let n = result.hidden_by_defaults;
        let noun = if n == 1 {
            "model matches"
        } else {
            "models match"
        };
        writeln!(
            output,
            "\n{n} more {noun} outside default filters. Pass --all (or adjust --max-price) to show them."
        )?;
    }
    Ok(())
}

pub(super) fn choose_model(
    catalog: &Catalog,
    signals: &SearchSignals,
    zdr_only: bool,
    mut prompt: impl FnMut(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    const PAGE: usize = 8;
    if catalog.offers().next().is_none() {
        return Err(NO_MODELS.into());
    }
    let curated: Vec<RankedOffer<'_>> = catalog
        .reviewed()
        .map(|offer| RankedOffer {
            offer,
            reviewed: offer.reviewed(),
            programming_rank: signals.programming.get(&offer.id).copied(),
            benchmark: signals.benchmarks.for_model(&offer.id),
        })
        .collect();
    let mut query = String::new();
    let mut searching = curated.is_empty();
    let mut unrestricted = false;
    let mut offset = 0usize;

    loop {
        let (items, hidden) = if !searching && query.is_empty() {
            (curated.clone(), 0)
        } else {
            let filter = SearchFilter {
                query: (!query.is_empty()).then(|| query.clone()),
                zdr_only,
                unrestricted,
                ..SearchFilter::default()
            };
            let res = filter.search(catalog, signals);
            if let Some(notice) = res.exact_notice {
                eprintln!("{notice}");
            }
            // A typed ID goes straight to the price review, after the same filters as search.
            if let Some(exact) = res.matches.iter().find(|item| item.offer.id == query) {
                return Ok(Some(exact.offer.id.clone()));
            }
            (res.matches, res.hidden_by_defaults)
        };

        let end = (offset + PAGE).min(items.len());
        let visible = if offset < items.len() {
            &items[offset..end]
        } else {
            &[]
        };

        let zdr_label = if zdr_only { "ZDR" } else { "ZDR off" };
        if !searching && query.is_empty() {
            if items.len() > PAGE {
                eprintln!(
                    "\nOpenRouter ({zdr_label}) · suggested models ({}–{} of {}) · type text to search",
                    offset + 1,
                    end,
                    items.len()
                );
            } else {
                eprintln!("\nOpenRouter ({zdr_label}) · suggested models · type text to search");
            }
        } else {
            let scope = if unrestricted { "all" } else { "filtered" };
            let q = if query.is_empty() {
                String::new()
            } else {
                format!(" · \"{query}\"")
            };
            eprintln!(
                "\nOpenRouter ({zdr_label} · {scope}{q}) · {}–{} of {}",
                if visible.is_empty() { 0 } else { offset + 1 },
                end,
                items.len()
            );
        }
        if visible.is_empty() {
            eprintln!("No matches. {SEARCH}");
        } else {
            for (i, item) in visible.iter().enumerate() {
                eprintln!("  {}  {} · {}", i + 1, label(item.offer), format_tags(item));
            }
        }
        if hidden > 0 {
            let noun = if hidden == 1 {
                "model matches"
            } else {
                "models match"
            };
            eprintln!("  ({hidden} more {noun} outside default filters · type * to toggle all)");
        }
        let hint = if !searching && query.is_empty() {
            if offset > 0 {
                "Number or search · > next · < back · * all · Enter cancels"
            } else {
                "Number or search · > next · * all · Enter cancels"
            }
        } else {
            "Number or search · > next · < back · * toggle filters · / suggested · Enter cancels"
        };
        let answer = prompt(hint)?;
        match answer.as_str() {
            "" => return Ok(None),
            "/" => {
                query.clear();
                searching = curated.is_empty();
                unrestricted = false;
                offset = 0;
            }
            "*" => {
                searching = true;
                unrestricted = !unrestricted;
                offset = 0;
            }
            ">" => {
                if end < items.len() {
                    offset = end;
                }
            }
            "<" => offset = offset.saturating_sub(PAGE),
            text => {
                if let Ok(n) = text.parse::<usize>()
                    && let Some(index) = n.checked_sub(1)
                    && let Some(choice) = visible.get(index)
                {
                    return Ok(Some(choice.offer.id.clone()));
                }
                searching = true;
                query = text.to_owned();
                offset = 0;
            }
        }
    }
}

pub(super) fn print_offer(offer: &Offer) {
    let zdr = if offer.zdr {
        if offer.strict_zdr {
            "Zero Data Retention · OpenRouter denies upstream prompt retention"
        } else {
            "Zero Data Retention · provider safety retention may apply"
        }
    } else {
        "Zero Data Retention off (--no-zdr) · prompts may be retained by model hosts"
    };
    eprintln!(
        "  {}\n  Up to USD {}/{} per million input/output tokens\n  Hold up to {}\n  {zdr}",
        label(offer),
        offer.input.per_million(),
        offer.output.per_million(),
        offer.maximum.compact()
    );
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
    Start,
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
            Self::Start
        }
    }
}

pub(super) struct Account {
    pub wallet: Wallet,
    pub router: Router,
}

#[derive(Debug)]
pub(super) struct Models {
    pub(super) catalog: Catalog,
    pub(super) signals: SearchSignals,
}

impl openrouter::Catalog for Models {
    fn search(&self, query: &str, all: bool) -> openrouter::Matches {
        let filter = SearchFilter {
            query: Some(query.into()),
            unrestricted: all,
            ..SearchFilter::default()
        };
        let results = filter.search(&self.catalog, &self.signals);
        let models = results
            .matches
            .into_iter()
            .filter_map(|item| {
                Some(openrouter::Model {
                    id: item.offer.id.clone().try_into().ok()?,
                    price: price(item.offer),
                })
            })
            .collect();
        openrouter::Matches {
            models,
            hidden: results.hidden_by_defaults,
            exact_notice: results.exact_notice,
        }
    }
}

impl Account {
    pub(super) async fn models(&self, login: &Login, zdr: bool) -> Result<Models, String> {
        let (catalog, signals) = tokio::join!(
            self.router.catalog(login, zdr),
            self.router.search_signals(login),
        );
        Ok(Models {
            catalog: catalog?,
            signals,
        })
    }

    pub(super) fn load(&self) -> Result<Option<Login>, String> {
        self.load_with(Login::load)
    }

    pub(super) fn load_with(
        &self,
        lookup: fn() -> std::io::Result<Option<Login>>,
    ) -> Result<Option<Login>, String> {
        let state = self.wallet.snapshot()?;
        let Some(id) = &state.connection else {
            return Ok(None);
        };
        let login = lookup()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::Unsupported => {
                    "Press Enter to check prices with your saved OpenRouter login."
                }
                _ => STORE,
            })?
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
            ledger.set_fallback(false)?;
            ledger.connection = Some(login.id().into());
            ledger.set_limit(limit);
            Ok(())
        })?;
        eprintln!("Connected to OpenRouter.");
        Ok(Some(login))
    }

    pub(super) fn logout(&self) -> Result<(), String> {
        let _exclusive = self.wallet.exclusive()?;
        self.wallet.update(|state| {
            state.set_fallback(false)?;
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
            ledger.set_limit(limit);
            Ok(())
        })?;
        print_ledger(&self.wallet.read()?);
        Ok(())
    }

    pub(super) async fn reconcile(&self, login: &Login) -> Result<(), String> {
        let current = self.wallet.read()?;
        if current.connection.as_deref() != Some(login.id()) {
            return Ok(());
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
        Ok(())
    }

    pub(super) async fn status(&self, login: &Login) -> Result<Next, String> {
        let current = self.wallet.read()?;
        if current.connection.as_deref() != Some(login.id()) {
            return Err(manual_review(&current).unwrap_or(CONNECT).into());
        }
        self.reconcile(login).await?;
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

    /// Both the terminal and the draft resolve only the record the person
    /// saw. The caller holds the paid request lock through this write.
    pub(super) fn resolve_seen(&self, seen: &Ledger) -> Result<(), &'static str> {
        self.wallet.update(|ledger| {
            if ledger != seen {
                return Err("The charge changed. Check it again.");
            }
            if let Some(h) = &ledger.pending {
                ledger.settle(h.number, h.maximum, true)
            } else {
                ledger.paused = false;
                Ok(())
            }
        })
    }

    pub(super) fn resolve(&self) -> Result<(), String> {
        let _lock = self.wallet.exclusive()?;
        let state = self.wallet.read()?;
        print_ledger(&state);
        if let Some(h) = &state.pending {
            if confirm(&format!(
                "Count the full hold of {} toward the request’s week? This will not make a payment. [y/N]",
                h.maximum.compact()
            ))? {
                self.resolve_seen(&state)?;
                print_ledger(&self.wallet.read()?);
            }
        } else if state.paused
            && confirm("Resume after reviewing the charge above the estimate? [y/N]")?
        {
            self.resolve_seen(&state)?;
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
        assert_eq!(Next::suggest(&ledger, usage, None), Next::Start);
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
