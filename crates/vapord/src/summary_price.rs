// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ask Trail for a summary's reference price without changing the model that runs.

use super::{
    ModelFamily, Path, ProviderKind, Value, automatic::QUOTE_UNAVAILABLE, mission_routing,
};
use crate::trail::pricing::{Counts, Receipt, price_references};
use std::time::Duration;
use vapor_providers::digest::Usage;

fn candidates(names: Vec<String>, family: ModelFamily, exact: &str) -> Vec<String> {
    let mut releases: Vec<_> = names
        .iter()
        .map(String::as_str)
        .filter_map(|id| {
            let (kind, version) = ModelFamily::release(id)?;
            (kind == family && id != exact).then_some((version, id))
        })
        .collect();
    releases.sort_unstable();
    releases.dedup();
    releases
        .into_iter()
        .rev()
        .map(|(_, id)| id.to_owned())
        .collect()
}

// Keep this separate from the actual model in the route and reservation.
// Both the preflight estimate and the final usage receipt use this release.
#[derive(Clone)]
pub(super) struct Reference {
    provider: &'static str,
    model: String,
}

pub(super) async fn forecast(
    path: &Path,
    key: &str,
    fuel: f64,
    provider: ProviderKind,
    native: &str,
) -> Result<(Reference, Value), &'static str> {
    let exact = mission_routing::forecast_model(provider, native).ok_or("model")?;
    let (family, _) = ModelFamily::release(exact).ok_or("model")?;
    let provider = vapor_providers::trail::provider(provider);
    // Only the forecast reads the login's history. Give it the full deadline
    // even if we had to look up several releases in Trail's price list.
    let timeout = Duration::from_secs(15);
    let reference = tokio::time::timeout(timeout, async {
        let mut reference = Reference {
            provider,
            model: exact.to_owned(),
        };
        if reference.has_price(path).await? {
            return Ok(reference);
        }
        let releases = price_references(path, provider)
            .await
            .ok_or(QUOTE_UNAVAILABLE)?;
        for model in candidates(releases, family, exact) {
            reference.model = model;
            if reference.has_price(path).await? {
                return Ok(reference);
            }
        }
        Err("price")
    })
    .await
    .map_err(|_| QUOTE_UNAVAILABLE)??;
    let report =
        crate::trail::forecast_with_timeout(path, key, Some(fuel), Some(&reference.model), timeout)
            .await
            .ok_or("meter")?;
    if !report["has_reference_price"].as_bool().ok_or("meter")? {
        return Err(QUOTE_UNAVAILABLE);
    }
    Ok((reference, report))
}

impl Reference {
    async fn has_price(&self, path: &Path) -> Result<bool, &'static str> {
        // Zero usage has no receipt, even for a priced model.
        let probe = Usage {
            input_tokens: 1,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_creation: None,
        };
        match self.receipt(path, &probe).await {
            Some(Receipt::Unpriced) => Ok(false),
            Some(Receipt::Priced { .. }) => Ok(true),
            _ => Err(QUOTE_UNAVAILABLE),
        }
    }

    async fn receipt(&self, path: &Path, usage: &Usage) -> Option<Receipt> {
        Counts::total(usage)?
            .quote(path, self.provider, &self.model)
            .await
    }

    pub(super) async fn price(&self, path: &Path, usage: &Usage) -> Option<(u64, String)> {
        match self.receipt(path, usage).await? {
            Receipt::Priced { microfuel, basis } => Some((microfuel, basis)),
            Receipt::Unpriced | Receipt::NoUsage => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn backup_helpers_use_only_their_own_family_for_pricing() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
case "$*" in
    "price-references --provider openai") echo '["gpt-5.6-terra","gpt-6.1-terra","gpt-6.1-terra"]' ;;
    "price-references --provider google") echo '["gemini-4-hydrogen"]' ;;
    *) exit 1 ;;
esac
"#,
            0o700,
        );
        for (provider, native, expected) in [
            (
                ProviderKind::Codex,
                "gpt-6.2-terra",
                &["gpt-6.1-terra", "gpt-5.6-terra"][..],
            ),
            (
                ProviderKind::Antigravity,
                "gemini-4.1-hydrogen-low",
                &["gemini-4-hydrogen"][..],
            ),
            (ProviderKind::Antigravity, "gemini-helium-low", &[][..]),
        ] {
            let exact = mission_routing::forecast_model(provider, native).unwrap();
            let (family, _) = ModelFamily::release(exact).unwrap();
            assert_eq!(
                candidates(
                    price_references(&bin, vapor_providers::trail::provider(provider))
                        .await
                        .unwrap(),
                    family,
                    exact
                ),
                expected
            );
        }
    }

    #[tokio::test]
    async fn only_helium_releases_can_supply_a_missing_helium_price() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
test "$*" = "price-references --provider google"
echo '["gemini-4-hydrogen","gemini-5-helium","gemini-6-helium-preview"]'
"#,
            0o700,
        );
        assert_eq!(
            candidates(
                price_references(&bin, "google").await.unwrap(),
                ModelFamily::Helium,
                "gemini-helium"
            ),
            ["gemini-5-helium"]
        );
    }

    #[tokio::test]
    async fn an_unpriced_family_waits_and_new_prices_take_effect_on_the_next_forecast() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
case "$1" in
    price-references)
        test "$2 $3" = "--provider anthropic"
        echo q >> "$0.catalog"
        if test -f "$0.bad"; then echo '["claude-sonnet-5-10",null]'; exit 0; fi
        echo '["claude-sonnet-5-9","claude-sonnet-5-10","claude-opus-6","claude-sonnet-6-preview","claude-sonnet-5-5","claude-sonnet-5","claude-sonnet-4-6"]' ;;
    helper-receipt)
        model=$(sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
        echo "$model" >> "$0.asked"
        if test -f "$0.broken"; then
            echo '{"microfuel":null,"reason":"no_usage"}'
        elif test -f "$0.priced" && grep -Fqx "$model" "$0.priced"; then
            echo '{"microfuel":1,"basis":"test"}'
        else
            echo '{"microfuel":null,"reason":"unpriced_call"}'
        fi ;;
    forecast)
        test "$6" = --model
        echo "$7" >> "$0.forecasts"
        grep -Fqx "$7" "$0.priced"
        echo '{"account":"login","has_reference_price":true,"fit":"no"}' ;;
    *) exit 1 ;;
esac
"#,
            0o700,
        );
        let check = || forecast(&bin, "login", 4.0, ProviderKind::Claude, "claude-sonnet-6");
        assert_eq!(check().await.err(), Some("price"));
        let catalog = dir.path().join("trail.catalog");
        assert_eq!(std::fs::read_to_string(&catalog).unwrap(), "q\n");
        let forecasts = dir.path().join("trail.forecasts");
        assert!(!forecasts.exists());
        let asked = dir.path().join("trail.asked");
        assert_eq!(
            std::fs::read_to_string(&asked).unwrap(),
            "claude-sonnet-6\nclaude-sonnet-5-10\nclaude-sonnet-5-9\nclaude-sonnet-5-5\nclaude-sonnet-5\nclaude-sonnet-4-6\n"
        );
        let priced = dir.path().join("trail.priced");
        std::fs::write(&priced, "claude-sonnet-5-9\nclaude-sonnet-5-10\n").unwrap();
        let broken = dir.path().join("trail.broken");
        std::fs::write(&asked, "").unwrap();
        std::fs::write(&broken, "").unwrap();
        assert_eq!(check().await.err(), Some(QUOTE_UNAVAILABLE));
        assert_eq!(
            std::fs::read_to_string(&asked).unwrap(),
            "claude-sonnet-6\n"
        );
        assert!(!forecasts.exists());
        std::fs::remove_file(broken).unwrap();
        let bad = dir.path().join("trail.bad");
        std::fs::write(&bad, "").unwrap();
        assert_eq!(check().await.err(), Some(QUOTE_UNAVAILABLE));
        assert!(!forecasts.exists());
        std::fs::remove_file(&bad).unwrap();
        let (reference, report) = check().await.unwrap();
        assert_eq!(reference.model, "claude-sonnet-5-10");
        assert_eq!(report["fit"], "no");
        std::fs::write(priced, "claude-sonnet-5-10\nclaude-sonnet-6\n").unwrap();
        // An exact price needs no catalog, even if its output is broken.
        std::fs::write(&bad, "").unwrap();
        assert_eq!(check().await.unwrap().0.model, "claude-sonnet-6");
        assert_eq!(std::fs::read_to_string(catalog).unwrap(), "q\nq\nq\n");
        assert_eq!(
            std::fs::read_to_string(forecasts).unwrap(),
            "claude-sonnet-5-10\nclaude-sonnet-6\n"
        );
    }

    /// A forecast reads every usage record of the login, which can take many seconds. All of them
    /// share one deadline, so the search for a price must not need a forecast for each release.
    /// `helper-receipt` answers from Trail's price list alone.
    #[tokio::test]
    async fn second_look_a_release_without_a_price_costs_no_second_forecast() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
case "$1" in
    price-references)
        test "$2 $3" = "--provider anthropic"
        echo '["claude-sonnet-5-5"]' ;;
    helper-receipt)
        case "$(cat)" in
            *'"model":"claude-sonnet-5-5"'*) echo '{"microfuel":1,"basis":"test"}' ;;
            *) echo '{"microfuel":null,"reason":"unpriced_call"}' ;;
        esac ;;
    forecast)
        echo "$7" >> "$0.forecasts"
        priced=false
        if test "$7" = claude-sonnet-5-5; then priced=true; fi
        printf '{"account":"login","has_reference_price":%s,"fit":"no"}\n' "$priced" ;;
    *) exit 1 ;;
esac
"#,
            0o700,
        );
        let native = "claude-sonnet-5-6";
        let (reference, _) = forecast(&bin, "login", 4.0, ProviderKind::Claude, native)
            .await
            .unwrap();
        assert_eq!(reference.model, "claude-sonnet-5-5");
        let forecasts = std::fs::read_to_string(dir.path().join("trail.forecasts")).unwrap();
        assert_eq!(forecasts, "claude-sonnet-5-5\n");
    }
}
