// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Ask Trail for a summary's reference price without changing the model that runs.

use super::{ModelFamily, Path, PathBuf, ProviderKind, Value, json, mission_routing, trail};
use std::{
    io::{BufReader, Read},
    time::{Duration, Instant},
};
use vapor_providers::digest::Usage;

// Trail 0.6.17 exposes individual forecasts but no catalog command. These are
// the summary releases in its data/rates.json. Only Trail supplies the rates.
const BUNDLED: &[&str] = &[
    "claude-sonnet-4-6",
    "claude-sonnet-5",
    "claude-sonnet-5-5",
    "gpt-5.6-terra",
    "gpt-6.1-terra",
    "gemini-4-hydrogen",
];

// Trail can learn additional releases between updates. Its cache only gives
// us names to ask about. A stale or malformed entry cannot authorize a call.
pub(super) fn cache_path() -> Option<PathBuf> {
    if cfg!(test)
        || ["VAPOR_TRAIL_NO_CACHE", "TRAIL_PARITY_HARNESS"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|v| v == "1"))
    {
        return None;
    }
    let dir = |key: &str| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = dir("VAPOR_TRAIL_RATES_CACHE") {
        return match path.strip_prefix("~") {
            Ok(rest) => Some(dir("HOME")?.join(rest)),
            Err(_) => Some(path),
        };
    }
    let root = dir("XDG_CACHE_HOME").or_else(|| dir("HOME").map(|home| home.join(".cache")))?;
    Some(root.join("vapor-trail/rates.json"))
}

fn candidates(cache: Option<PathBuf>, family: ModelFamily, exact: &str) -> Vec<String> {
    let data: Option<Value> = cache.and_then(|path| {
        let file = vapor_os::private_file::open_regular(&path).ok()?;
        serde_json::from_reader(BufReader::new(file.take(4 * 1024 * 1024))).ok()
    });
    let provider = vapor_providers::trail::provider(family.provider());
    let cached = data
        .as_ref()
        .and_then(|v| v["providers"][provider].as_object())
        .into_iter()
        .flat_map(|models| models.keys().map(String::as_str));
    let mut releases: Vec<_> = BUNDLED
        .iter()
        .copied()
        .chain(cached)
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
    cache: Option<PathBuf>,
) -> Result<(Reference, Value), &'static str> {
    let exact = mission_routing::forecast_model(provider, native).ok_or("model")?;
    let (family, _) = ModelFamily::release(exact).ok_or("model")?;
    let provider = vapor_providers::trail::provider(provider);
    // Share the existing background forecast deadline across all attempts.
    let deadline = Instant::now() + Duration::from_secs(15);
    let ask = async |model: &str| {
        crate::trail::forecast_with_timeout(
            path,
            key,
            Some(fuel),
            Some(model),
            deadline.checked_duration_since(Instant::now())?,
        )
        .await
    };
    let report = ask(exact).await.ok_or("meter")?;
    if report["has_reference_price"].as_bool().ok_or("meter")? {
        return Ok((
            Reference {
                provider,
                model: exact.to_owned(),
            },
            report,
        ));
    }
    let id = exact.to_owned();
    let releases = crate::blocking::run(move || candidates(cache, family, &id))
        .await
        .map_err(|_| "meter")?;
    for model in releases {
        let report = ask(&model).await.ok_or("meter")?;
        if report["has_reference_price"].as_bool().ok_or("meter")? {
            return Ok((Reference { provider, model }, report));
        }
    }
    Err("price")
}

impl Reference {
    pub(super) async fn price(&self, path: &Path, usage: &Usage) -> Option<(u64, String)> {
        let body = json!({
            "provider": self.provider, "model": self.model,
            "input": usage.input_tokens, "output": usage.output_tokens,
            "cache_read": usage.cache_read_input_tokens,
            "cache_write": usage.cache_creation_input_tokens,
            "cache_write_1h": usage.cache_creation.as_ref().map(|c| c.ephemeral_1h_input_tokens)
        });
        let quote = trail(path, "helper-receipt", &body).await?;
        let amount = quote["microfuel"].as_u64()?;
        let basis = quote["basis"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)?;
        Some((amount, basis.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_helpers_use_only_their_own_family_for_pricing() {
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
        ] {
            let exact = mission_routing::forecast_model(provider, native).unwrap();
            let (family, _) = ModelFamily::release(exact).unwrap();
            assert_eq!(candidates(None, family, exact), expected);
        }
    }

    #[tokio::test]
    async fn an_unpriced_family_waits_and_new_prices_take_effect_on_the_next_forecast() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        let cache = dir.path().join("rates.json");
        std::fs::write(
            &cache,
            json!({"providers":{"anthropic":{
                "claude-sonnet-5-9":{}, "claude-sonnet-5-10":{}, "claude-opus-6":{},
                "claude-sonnet-6-preview":{}
            }}})
            .to_string(),
        )
        .unwrap();
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
set -eu
test "$1" = forecast
test "$6" = --model
echo "$7" >> "$0.asked"
case "$7" in
    claude-sonnet-*) priced=false ;;
    *) exit 1 ;;
esac
if test -f "$0.priced" && grep -Fqx "$7" "$0.priced"; then priced=true; fi
printf '{"account":"login","has_reference_price":%s,"fit":"no"}\n' "$priced"
"#,
            0o700,
        );
        let check = || {
            forecast(
                &bin,
                "login",
                4.0,
                ProviderKind::Claude,
                "claude-sonnet-6",
                Some(cache.clone()),
            )
        };
        assert_eq!(check().await.err(), Some("price"));
        let asked = dir.path().join("trail.asked");
        assert_eq!(
            std::fs::read_to_string(&asked).unwrap(),
            "claude-sonnet-6\nclaude-sonnet-5-10\nclaude-sonnet-5-9\nclaude-sonnet-5-5\nclaude-sonnet-5\nclaude-sonnet-4-6\n"
        );
        let priced = dir.path().join("trail.priced");
        std::fs::write(&priced, "claude-sonnet-5-9\nclaude-sonnet-5-10\n").unwrap();
        let (reference, report) = check().await.unwrap();
        assert_eq!(reference.model, "claude-sonnet-5-10");
        assert_eq!(report["fit"], "no");
        std::fs::write(priced, "claude-sonnet-5-10\nclaude-sonnet-6\n").unwrap();
        assert_eq!(check().await.unwrap().0.model, "claude-sonnet-6");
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
        let (reference, _) = forecast(&bin, "login", 4.0, ProviderKind::Claude, native, None)
            .await
            .unwrap();
        assert_eq!(reference.model, "claude-sonnet-5-5");
        let forecasts = std::fs::read_to_string(dir.path().join("trail.forecasts")).unwrap();
        assert_eq!(forecasts, "claude-sonnet-5-5\n");
    }
}
