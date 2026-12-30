// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Filtered search and ranking for OpenRouter models.
//!
//! Pure, zero-I/O parsing and filtering over OpenRouter's catalog, OpenRouter's
//! programming-category traffic list, and coding benchmarks from aicharts.io.

use super::{
    allowance::Usd,
    routing::{Catalog, Offer, REVIEWED, Reviewed, valid_model},
};
use serde_json::Value;
use std::collections::BTreeMap;

/// Default maximum input token rate (`$5/M`) for OpenRouter search.
pub const DEFAULT_MAX_INPUT_PER_M: &str = "5";
/// Default maximum output token rate (`$15/M`) for OpenRouter search.
pub const DEFAULT_MAX_OUTPUT_PER_M: &str = "15";
/// Minimum healthy ZDR tool endpoints that count as active traffic when a model
/// is outside OpenRouter's top programming list and Vapor's curated lineup.
pub const DEFAULT_MIN_ZDR_ENDPOINTS: u16 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkKind {
    TerminalBench,
    CursorBench,
    GameBench,
    MirrorCode,
}

impl BenchmarkKind {
    pub const fn short(self) -> &'static str {
        match self {
            Self::TerminalBench => "TB",
            Self::CursorBench => "CB",
            Self::GameBench => "GB",
            Self::MirrorCode => "MC",
        }
    }

    /// Agentic coding benchmarks outrank standalone code generation when
    /// comparing models with different reported metrics.
    const fn priority(self) -> u8 {
        match self {
            Self::TerminalBench | Self::CursorBench => 0,
            Self::MirrorCode => 1,
            Self::GameBench => 2,
        }
    }

    /// Default minimum score (in tenths of a point) for a coding benchmark to
    /// qualify a model outside OpenRouter's top programming traffic list.
    const fn default_floor_tenths(self) -> u16 {
        match self {
            Self::TerminalBench => 250,
            Self::CursorBench => 350,
            Self::GameBench => 450,
            Self::MirrorCode => 350,
        }
    }
}

/// A model's headline coding benchmark score, stored in tenths of a point
/// (`56.97` -> `570`) so ranking and comparisons never use floating point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Benchmark {
    pub kind: BenchmarkKind,
    pub score_tenths: u16,
}

impl Benchmark {
    pub fn whole_percent(self) -> u16 {
        (self.score_tenths + 5) / 10
    }

    pub fn label(self) -> String {
        let pct = self.whole_percent();
        match self.kind {
            BenchmarkKind::GameBench => format!("{} {pct}", self.kind.short()),
            _ => format!("{} {pct}%", self.kind.short()),
        }
    }

    pub fn meets_default_floor(self) -> bool {
        self.score_tenths >= self.kind.default_floor_tenths()
    }
}

/// Normalize an OpenRouter model ID or aicharts slug to a common lowercase
/// hyphenated key (e.g. `deepseek/deepseek-v4.1-flash-1214` -> `deepseek-v4-1-flash-1214`).
pub fn norm_slug(raw: &str) -> String {
    let tail = raw
        .split_once('/')
        .map_or(raw, |(_, name)| name)
        .strip_suffix(":free")
        .unwrap_or_else(|| raw.split_once('/').map_or(raw, |(_, name)| name));
    let mut out = String::with_capacity(tail.len());
    let mut prev_dash = true;
    for ch in tail.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn tenths(value: &Value) -> Option<u16> {
    let n = value.as_f64()?;
    if !n.is_finite() || !(0.0..=100.0).contains(&n) {
        return None;
    }
    Some((n * 10.0).round() as u16)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Benchmarks(BTreeMap<String, Benchmark>);

impl Benchmarks {
    /// Parse `https://aicharts.io/api/releases`. Unknown or malformed rows are
    /// skipped rather than failing the whole catalog.
    pub fn parse(response: &Value) -> Self {
        let Some(releases) = response["releases"].as_array() else {
            return Self::default();
        };
        let mut by_slug = BTreeMap::new();
        for row in releases {
            let Some(slug) = row["slug"].as_str() else {
                continue;
            };
            let key = norm_slug(slug);
            if key.is_empty() {
                continue;
            }
            if let Some(bench) = Self::extract(row) {
                by_slug.insert(key, bench);
            }
        }
        Self(by_slug)
    }

    fn extract(row: &Value) -> Option<Benchmark> {
        if let Some(score) = tenths(&row["terminalBench"]["accuracy"]) {
            return Some(Benchmark {
                kind: BenchmarkKind::TerminalBench,
                score_tenths: score,
            });
        }
        if let Some(entries) = row["cursorBench"].as_array()
            && let Some(score) = entries
                .iter()
                .filter_map(|e| tenths(&e["score"]).or_else(|| tenths(&e["accuracy"])))
                .max()
        {
            return Some(Benchmark {
                kind: BenchmarkKind::CursorBench,
                score_tenths: score,
            });
        }
        if let Some(entries) = row["epoch"].as_array()
            && let Some(score) = entries
                .iter()
                .filter(|e| e["benchmark"] == "mirrorCode")
                .filter_map(|e| tenths(&e["score"]))
                .max()
        {
            return Some(Benchmark {
                kind: BenchmarkKind::MirrorCode,
                score_tenths: score,
            });
        }
        if let Some(entries) = row["gameBench"].as_array()
            && let Some(score) = entries.iter().filter_map(|e| tenths(&e["score"])).max()
        {
            return Some(Benchmark {
                kind: BenchmarkKind::GameBench,
                score_tenths: score,
            });
        }
        None
    }

    pub fn for_model(&self, model_id: &str) -> Option<Benchmark> {
        self.0.get(&norm_slug(model_id)).copied()
    }
}

/// Parse `/api/v1/models?category=programming` into 1-based OpenRouter
/// programming-volume ranks.
pub fn parse_programming_ranks(response: &Value) -> BTreeMap<String, u16> {
    let mut ranks = BTreeMap::new();
    let Some(items) = response["data"].as_array() else {
        return ranks;
    };
    let mut rank: u16 = 0;
    for item in items {
        let Some(id) = item["id"].as_str().filter(|m| valid_model(m)) else {
            continue;
        };
        rank = rank.saturating_add(1);
        ranks.entry(id.to_owned()).or_insert(rank);
    }
    ranks
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchSignals {
    pub programming: BTreeMap<String, u16>,
    pub benchmarks: Benchmarks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFilter {
    pub query: Option<String>,
    pub zdr_only: bool,
    /// Applies the default `$5/$15` per million input/output cap unless disabled
    /// by `--all`, `--max-price`, or `--min-bench`.
    pub default_price_cap: bool,
    /// Explicit `--max-price` output ceiling; honored even alongside `--all`.
    pub max_output: Option<Usd>,
    pub min_zdr_endpoints: u16,
    /// Explicit `--min-bench` floor (0-100); overrides the default benchmark floor.
    pub min_bench: Option<u16>,
    pub open_weight_only: bool,
    /// When true (`--all`), bypasses default traffic, benchmark-floor, and default price caps.
    pub unrestricted: bool,
}

impl Default for SearchFilter {
    fn default() -> Self {
        Self {
            query: None,
            zdr_only: true,
            default_price_cap: true,
            max_output: None,
            min_zdr_endpoints: DEFAULT_MIN_ZDR_ENDPOINTS,
            min_bench: None,
            open_weight_only: false,
            unrestricted: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RankedOffer<'a> {
    pub offer: &'a Offer,
    pub reviewed: Option<&'static Reviewed>,
    pub programming_rank: Option<u16>,
    pub benchmark: Option<Benchmark>,
}

#[derive(Debug, Clone)]
pub struct SearchResult<'a> {
    pub matches: Vec<RankedOffer<'a>>,
    /// Count of offers matching explicit constraints (query, ZDR, open-weight,
    /// explicit `--max-price`, explicit `--min-bench`) that were hidden only by
    /// default price, traffic, or benchmark-floor filters.
    pub hidden_by_defaults: usize,
    /// Explain an exact ID that would be absent from ordinary search.
    pub exact_notice: Option<&'static str>,
}

impl SearchFilter {
    pub fn has_narrowing_overrides(&self) -> bool {
        self.query.as_deref().is_some_and(|q| !q.trim().is_empty())
            || self.unrestricted
            || !self.zdr_only
            || !self.default_price_cap
            || self.max_output.is_some()
            || self.open_weight_only
            || self.min_bench.is_some()
    }

    pub fn search<'a>(&self, catalog: &'a Catalog, signals: &SearchSignals) -> SearchResult<'a> {
        let tokens: Vec<String> = self
            .query
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        let raw_query = self
            .query
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let has_any_zdr_counts = catalog.offers().any(|o| o.zdr_endpoints > 0);
        let default_in = Usd::per_million_limit(DEFAULT_MAX_INPUT_PER_M);
        let default_out = Usd::per_million_limit(DEFAULT_MAX_OUTPUT_PER_M);

        let mut matches = Vec::new();
        let mut hidden_by_defaults = 0usize;
        let mut exact_notice = None;

        for offer in catalog.offers() {
            // Explicit hard constraints never count as hidden_by_defaults.
            if self.zdr_only && !offer.zdr {
                continue;
            }
            if self.open_weight_only && !offer.open_weight {
                continue;
            }
            if let Some(cap) = self.max_output
                && offer.output > cap
            {
                continue;
            }
            let reviewed = offer.reviewed();
            if !tokens.is_empty() && !matches_query(offer, reviewed, &tokens) {
                continue;
            }

            let programming_rank = signals.programming.get(&offer.id).copied();
            let benchmark = signals.benchmarks.for_model(&offer.id);

            if let Some(floor) = self.min_bench
                && !benchmark.is_some_and(|b| b.whole_percent() >= floor)
            {
                continue;
            }

            // Default price ceiling applies unless lifted by `--all` or an explicit `--max-price`.
            let passes_default_price = self.unrestricted
                || !self.default_price_cap
                || (default_in.is_none_or(|cap| offer.input <= cap)
                    && default_out.is_none_or(|cap| offer.output <= cap));

            // Default traffic & coding-benchmark gate: keep curated models,
            // OpenRouter top programming models, models passing an explicit
            // `--min-bench`, models meeting the coding benchmark floor, or models
            // backed by active ZDR host traffic.
            let passes_default_traffic = if self.unrestricted
                || reviewed.is_some()
                || programming_rank.is_some()
                || self.min_bench.is_some()
                || benchmark.is_some_and(Benchmark::meets_default_floor)
            {
                true
            } else if benchmark.is_some() {
                false
            } else if has_any_zdr_counts {
                offer.zdr_endpoints >= self.min_zdr_endpoints
            } else {
                true
            };

            // [prompt.models] A full ID can reveal a model, never lift an explicit
            // filter, change its quote, or grant permission to use it.
            if !passes_default_price || !passes_default_traffic {
                if !offer.id.eq_ignore_ascii_case(&raw_query) {
                    hidden_by_defaults += 1;
                    continue;
                }
                exact_notice = Some(if !passes_default_price {
                    "Exact match exceeds the default price filter."
                } else if benchmark.is_some() {
                    "Exact match is below the default benchmark score."
                } else {
                    "Exact match has fewer hosts than the default filter requires."
                });
            }
            matches.push(RankedOffer {
                offer,
                reviewed,
                programming_rank,
                benchmark,
            });
        }

        matches.sort_by(|a, b| sort_key(a, &raw_query).cmp(&sort_key(b, &raw_query)));
        SearchResult {
            matches,
            hidden_by_defaults,
            exact_notice,
        }
    }
}

fn matches_query(offer: &Offer, reviewed: Option<&Reviewed>, tokens: &[String]) -> bool {
    let id = offer.id.to_ascii_lowercase();
    let name = offer.name.to_ascii_lowercase();
    let rev_name = reviewed.map(|r| r.name.to_ascii_lowercase());
    let rev_note = reviewed.map(|r| r.note.to_ascii_lowercase());
    tokens.iter().all(|tok| {
        if let Some(level) = tok.strip_prefix("effort:") {
            return offer.reasoning.efforts.contains(&level);
        }
        if tok == "persistent" {
            return offer.reasoning.persistent;
        }
        id.contains(tok)
            || name.contains(tok)
            || rev_name.as_deref().is_some_and(|n| n.contains(tok))
            || rev_note.as_deref().is_some_and(|n| n.contains(tok))
    })
}

fn reviewed_index(reviewed: Option<&Reviewed>) -> usize {
    reviewed
        .and_then(|r| REVIEWED.iter().position(|entry| entry.id == r.id))
        .unwrap_or(usize::MAX)
}

fn sort_key<'a>(
    item: &RankedOffer<'a>,
    raw_query: &str,
) -> (bool, usize, u16, u8, u16, u16, Usd, &'a str) {
    // Keep the same suggestions in Home and the terminal, even if traffic changes.
    let partial = !item.offer.id.eq_ignore_ascii_case(raw_query);
    let rev_pos = reviewed_index(item.reviewed);
    let prog = item.programming_rank.unwrap_or(u16::MAX);
    let bench_prio = item.benchmark.map_or(u8::MAX, |b| b.kind.priority());
    let inv_bench = u16::MAX - item.benchmark.map_or(0, |b| b.score_tenths);
    let inv_zdr = u16::MAX - item.offer.zdr_endpoints;
    (
        partial,
        rev_pos,
        prog,
        bench_prio,
        inv_bench,
        inv_zdr,
        item.offer.output,
        item.offer.id.as_str(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::routing::{ZdrDirectory, fixture, zdr_fixture};
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn norm_slug_matches_openrouter_ids_to_aicharts_slugs() {
        assert_eq!(
            norm_slug("deepseek/deepseek-v4.1-flash-1214"),
            "deepseek-v4-1-flash-1214"
        );
        assert_eq!(norm_slug("z-ai/glm-5.4"), "glm-5-4");
        assert_eq!(norm_slug("moonshotai/kimi-k3"), "kimi-k3");
        assert_eq!(norm_slug("qwen/qwen4-35b-a3b"), "qwen4-35b-a3b");
        assert_eq!(
            norm_slug("deepseek-v4-1-flash-1214"),
            "deepseek-v4-1-flash-1214"
        );
    }

    #[test]
    fn benchmarks_prefer_mirror_code_over_game_bench() {
        let bench = Benchmarks::parse(&json!({"releases":[{
            "slug": "deepseek-v4-1-flash",
            "gameBench": [{"score": 68.7}],
            "epoch": [{"benchmark": "mirrorCode", "score": 64.4}]
        }]}));
        let got = bench.for_model("deepseek/deepseek-v4.1-flash").unwrap();
        assert_eq!(got.kind, BenchmarkKind::MirrorCode);
        assert_eq!(got.label(), "MC 64%");
    }

    #[test]
    fn openrouter_effort_and_persistent_are_separate_search_terms() {
        let mut long = fixture("test/long", "0.000001");
        long["reasoning"] = json!({"supported_efforts":["high", "low", "persistent", "bogus"],
            "default_effort":"low", "persistent":true});
        let mut fixed = fixture("test/fixed", "0.000001");
        fixed["reasoning"] = json!({"persistent":"true"});
        let mut all = fixture("test/all", "0.000001");
        all["reasoning"] = json!({"supported_efforts":null, "mandatory":true});
        let raw = Catalog::parse(&json!({"data":[long, fixed, all]})).unwrap();
        let zdr = ZdrDirectory::parse(&json!({"data":[
            zdr_fixture("test/long", "a/1", "0.000001", "0.000001", true),
            zdr_fixture("test/fixed", "a/2", "0.000001", "0.000001", true),
            zdr_fixture("test/all", "a/3", "0.000001", "0.000001", true)
        ]}))
        .unwrap();
        let catalog = raw.apply_zdr(&zdr, true);
        let found = |query: &str| {
            let filter = SearchFilter {
                query: Some(query.into()),
                unrestricted: true,
                ..Default::default()
            };
            let result = filter.search(&catalog, &SearchSignals::default());
            result
                .matches
                .into_iter()
                .map(|m| m.offer.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(found("persistent"), ["test/long"]);
        assert_eq!(found("long effort:HIGH"), ["test/long"]);
        assert_eq!(found("effort:max"), ["test/all"]);
        for invalid in [
            "effort:none",
            "effort:bogus",
            "effort:persistent",
            "effort:ultra",
        ] {
            assert!(found(invalid).is_empty(), "{invalid}");
        }
    }

    // [prompt.models] A longer ID sharing the same prefix cannot replace a named model.
    #[test]
    fn exact_models_respect_explicit_limits_and_suggestions_precede_traffic() {
        let k3 = "moonshotai/kimi-k3";
        let pro = "moonshotai/kimi-k3.1-pro";
        let mistral = "mistralai/mistral-5-flash";
        let niche = "lab/niche";
        let busy = "lab/popular";
        let mut old = fixture(k3, "1e-7");
        old["pricing"]["completion"] = json!("0.0000159");
        let mut closed = fixture(niche, "1e-7");
        closed["is_open_weight"] = json!(false);
        let raw = Catalog::parse(&json!({"data":[
            old, fixture(pro, "1e-7"), fixture(mistral, "1e-7"), closed, fixture(busy, "1e-7")
        ]}))
        .unwrap();
        let hosts =
            [k3, pro, mistral, niche, busy].map(|id| zdr_fixture(id, "host", "1e-7", "1e-6", true));
        let catalog = raw.apply_zdr(&ZdrDirectory::parse(&json!({"data":hosts})).unwrap(), true);
        let signals = SearchSignals {
            programming: parse_programming_ranks(&json!({"data":[{"id":busy},{"id":mistral}]})),
            ..SearchSignals::default()
        };
        let find = |q: &str, options: SearchFilter| {
            SearchFilter {
                query: Some(q.into()),
                ..options
            }
            .search(&catalog, &signals)
            .matches
            .into_iter()
            .map(|m| m.offer.id.as_str())
            .collect::<Vec<_>>()
        };
        let exact = SearchFilter {
            query: Some(k3.into()),
            ..Default::default()
        }
        .search(&catalog, &signals);
        assert_eq!(exact.hidden_by_defaults, 0);
        assert!(exact.exact_notice.unwrap().contains("price"));
        assert_eq!(
            find(" MOONSHOTAI/KIMI-K3 ", SearchFilter::default()),
            [k3, pro]
        );
        assert_eq!(find("kimi-k3", SearchFilter::default()), [pro]);
        assert_eq!(find("", SearchFilter::default()), [mistral, pro, busy]);
        assert_eq!(find(niche, SearchFilter::default()), [niche]);
        assert!(find("lab/nich", SearchFilter::default()).is_empty());
        assert_eq!(
            find(
                k3,
                SearchFilter {
                    max_output: Usd::per_million_limit("15"),
                    ..SearchFilter::default()
                }
            ),
            [pro]
        );
        assert!(
            find(
                niche,
                SearchFilter {
                    open_weight_only: true,
                    ..SearchFilter::default()
                }
            )
            .is_empty()
        );
        assert!(
            find(
                niche,
                SearchFilter {
                    min_bench: Some(50),
                    ..SearchFilter::default()
                }
            )
            .is_empty()
        );
        assert!(
            SearchFilter {
                query: Some(pro.into()),
                ..SearchFilter::default()
            }
            .search(&raw, &signals)
            .matches
            .is_empty()
        );
    }

    #[test]
    fn default_filters_and_explicit_overrides_behave_consistently() {
        let mut pricey = fixture("anthropic/claude-opus-5.6", "0.000004");
        pricey["pricing"]["completion"] = json!("0.000020");
        let low_traffic = fixture("niche/tiny-model", "0.0000001");
        let weak_bench = fixture("deepseek/deepseek-v4-pro-0813", "0.000001");
        let strong_popular = fixture("z-ai/glm-5.3", "0.00000045");
        let curated = fixture("z-ai/glm-5.3-flash", "0.0000001");
        let mut non_zdr_bench = fixture("qwen/qwen4-max", "0.000001");
        non_zdr_bench["is_open_weight"] = json!(false);
        non_zdr_bench["pricing"]["completion"] = json!("0.000004");

        let raw = Catalog::parse(&json!({"data":[
            pricey, low_traffic, weak_bench, strong_popular, curated, non_zdr_bench
        ]}))
        .unwrap();
        let zdr = ZdrDirectory::parse(&json!({"data":[
            zdr_fixture("anthropic/claude-opus-5.6", "a/1", "0.000004", "0.000020", true),
            zdr_fixture("anthropic/claude-opus-5.6", "a/2", "0.000004", "0.000020", true),
            zdr_fixture("anthropic/claude-opus-5.6", "a/3", "0.000004", "0.000020", true),
            zdr_fixture("niche/tiny-model", "n/1", "0.0000001", "0.000001", true),
            zdr_fixture("deepseek/deepseek-v4-pro-0813", "d/1", "0.000001", "0.000003", true),
            zdr_fixture("deepseek/deepseek-v4-pro-0813", "d/2", "0.000001", "0.000003", true),
            zdr_fixture("deepseek/deepseek-v4-pro-0813", "d/3", "0.000001", "0.000003", true),
            zdr_fixture("z-ai/glm-5.3", "g/1", "0.00000045", "0.000002", true),
            zdr_fixture("z-ai/glm-5.3", "g/2", "0.00000045", "0.000002", true),
            zdr_fixture("z-ai/glm-5.3", "g/3", "0.00000045", "0.000002", true),
            zdr_fixture("z-ai/glm-5.3-flash", "glm/1", "0.0000001", "0.0000003", true),
        ]}))
        .unwrap();
        let catalog = raw.apply_zdr(&zdr, true);

        let signals = SearchSignals {
            programming: parse_programming_ranks(&json!({"data":[
                {"id": "z-ai/glm-5.3-flash"}
            ]})),
            benchmarks: Benchmarks::parse(&json!({"releases":[
                {"slug": "glm-5-3-flash", "terminalBench": {"accuracy": 56.97}},
                {"slug": "deepseek-v4-pro-0813", "terminalBench": {"accuracy": 18.0}},
                {"slug": "glm-5-3", "gameBench": [{"score": 70.5}]},
                {"slug": "claude-opus-5-6", "terminalBench": {"accuracy": 70.3}},
                {"slug": "qwen4-max", "terminalBench": {"accuracy": 45.15}}
            ]})),
        };

        let result = SearchFilter::default().search(&catalog, &signals);
        let ids: Vec<_> = result.matches.iter().map(|m| m.offer.id.as_str()).collect();
        assert_eq!(ids, vec!["z-ai/glm-5.3-flash", "z-ai/glm-5.3"]);
        assert_eq!(result.hidden_by_defaults, 3);
        assert_eq!(result.matches[0].benchmark.unwrap().label(), "TB 57%");
        assert_eq!(result.matches[1].benchmark.unwrap().label(), "GB 71");

        // --all --max-price 5 still honors the explicit --max-price 5 ceiling!
        let all_capped = SearchFilter {
            unrestricted: true,
            default_price_cap: false,
            max_output: Usd::per_million_limit("5"),
            ..SearchFilter::default()
        }
        .search(&catalog, &signals);
        let all_capped_ids: Vec<_> = all_capped
            .matches
            .iter()
            .map(|m| m.offer.id.as_str())
            .collect();
        assert!(!all_capped_ids.contains(&"anthropic/claude-opus-5.6"));
        assert_eq!(all_capped_ids.len(), 4);
        assert_eq!(all_capped.hidden_by_defaults, 0);

        // --min-bench 15 allows TB 18% even though it is below the default 25% floor.
        let low_bench = SearchFilter {
            min_bench: Some(15),
            default_price_cap: false,
            ..SearchFilter::default()
        }
        .search(&catalog, &signals);
        let low_bench_ids: Vec<_> = low_bench
            .matches
            .iter()
            .map(|m| m.offer.id.as_str())
            .collect();
        assert_eq!(
            low_bench_ids,
            vec![
                "z-ai/glm-5.3-flash",
                "anthropic/claude-opus-5.6",
                "deepseek/deepseek-v4-pro-0813",
                "z-ai/glm-5.3"
            ]
        );

        // --no-zdr keeps benchmarked non-ZDR models like qwen/qwen4-max!
        let non_zdr_catalog = raw.apply_zdr(&zdr, false);
        let non_zdr = SearchFilter {
            zdr_only: false,
            ..SearchFilter::default()
        }
        .search(&non_zdr_catalog, &signals);
        let non_zdr_ids: Vec<_> = non_zdr
            .matches
            .iter()
            .map(|m| m.offer.id.as_str())
            .collect();
        assert!(non_zdr_ids.contains(&"qwen/qwen4-max"), "{non_zdr_ids:?}");
    }

    proptest! {
        #[test]
        fn norm_slug_never_panics_and_is_ascii_slug(s in ".{0,120}") {
            let slug = norm_slug(&s);
            prop_assert!(slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
            prop_assert!(!slug.starts_with('-') && !slug.ends_with('-'));
            prop_assert!(!slug.contains("--"));
        }
    }
}
