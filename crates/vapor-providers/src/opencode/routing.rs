// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The person names the model. A price listing confers no authority to accept
//! a tool or continue a run.

use super::{allowance::Usd, request::Review};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use vapor_proto::home::PaidFallback;

pub const CONTEXT: u64 = 65_536;
pub const OUTPUT: u64 = 4_096;
pub const MAX_OUTPUT: u64 = 16_384;
const MAX_ZDR_TAGS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Daily,
    Frontier,
}

impl Tier {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Frontier => "frontier",
        }
    }
}

/// A curated model suggested by Vapor's OpenCode guide.
#[derive(Debug, Clone, Copy)]
pub struct Reviewed {
    pub id: &'static str,
    pub name: &'static str,
    pub canonical: &'static str,
    pub tier: Tier,
    pub note: &'static str,
    /// Whether this release may inherit automatic tool approval without an explicit --auto.
    pub inherit_approvals: bool,
}

pub(crate) const KIMI_PRO: Reviewed = Reviewed {
    id: "moonshotai/kimi-k3.1-pro",
    name: "Kimi K3.1 Pro",
    canonical: "moonshotai/kimi-k3.1-pro-20261023",
    tier: Tier::Frontier,
    note: "planning and terminal work",
    inherit_approvals: true,
};

pub(crate) const GLM_5_4: Reviewed = Reviewed {
    id: "z-ai/glm-5.4",
    name: "GLM 5.4",
    canonical: "z-ai/glm-5.4-20261202",
    tier: Tier::Frontier,
    note: "changes across files",
    inherit_approvals: true,
};

pub const MISTRAL_FLASH: Reviewed = Reviewed {
    id: "mistralai/mistral-5-flash",
    name: PaidFallback::MODEL,
    canonical: "mistralai/mistral-5-flash-20261217",
    tier: Tier::Daily,
    note: "everyday edits",
    inherit_approvals: true,
};

pub const GLIMMER: Reviewed = Reviewed {
    id: "meta/muse-glimmer-1.5",
    name: "Muse Glimmer 1.5",
    canonical: "meta/muse-glimmer-1.5-20261218",
    tier: Tier::Daily,
    note: "30B coding model",
    inherit_approvals: false,
};

// [prompt.models] Start with the three Home shortcuts. An unavailable release drops out.
pub const REVIEWED: [Reviewed; 7] = [
    MISTRAL_FLASH,
    KIMI_PRO,
    GLM_5_4,
    Reviewed {
        id: "qwen/qwen4-35b-a3b",
        name: "Qwen4 35B A3B",
        canonical: "qwen/qwen4-35b-a3b-20261203",
        tier: Tier::Daily,
        note: "small, focused tasks",
        inherit_approvals: true,
    },
    Reviewed {
        id: "z-ai/glm-5.3-flash",
        name: "GLM 5.3 Flash",
        canonical: "z-ai/glm-5.3-flash-20260826",
        tier: Tier::Daily,
        note: "short fixes",
        inherit_approvals: true,
    },
    Reviewed {
        id: "xiaomi/mimo-v2.6-pro",
        name: "MiMo V2.6 Pro",
        canonical: "xiaomi/mimo-v2.6-pro-20260921",
        tier: Tier::Frontier,
        note: "coding and review",
        inherit_approvals: true,
    },
    GLIMMER,
];

pub fn reviewed_by_id(id: &str) -> Option<&'static Reviewed> {
    REVIEWED.iter().find(|model| model.id == id)
}

pub use vapor_proto::home::valid_openrouter_model as valid_model;

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && tag
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'"'))
}

fn clean_display_name(raw: Option<&str>, fallback: &str) -> String {
    let Some(raw) = raw else {
        return fallback.to_owned();
    };
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).take(120).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// OpenRouter's model catalog describes capabilities, independent of the
/// variants installed in OpenCode. Only known labels reach the terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reasoning {
    pub efforts: Vec<&'static str>,
    pub persistent: bool,
}

impl Reasoning {
    fn parse(info: &Value) -> Self {
        // https://openrouter.ai/docs/guides/best-practices/reasoning-tokens
        // null accepts every gateway effort. An absent key offers no selector.
        let levels = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        let supports = |level: &&str| {
            if *level == "none" && info["mandatory"] == true {
                return false;
            }
            match info.get("supported_efforts") {
                Some(Value::Null) => true,
                Some(Value::Array(list)) => list.iter().any(|e| e == *level),
                _ => false,
            }
        };
        Self {
            efforts: levels.into_iter().filter(supports).collect(),
            persistent: info["persistent"] == true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub id: String,
    pub canonical: String,
    pub name: String,
    pub open_weight: bool,
    pub reasoning: Reasoning,
    pub context: u64,
    pub max_output: u64,
    pub input: Usd,
    pub output: Usd,
    pub maximum: Usd,
    /// True when outbound requests enforce OpenRouter Zero Data Retention.
    pub zdr: bool,
    /// True when every pinned ZDR endpoint has `safety_retention: false`.
    pub strict_zdr: bool,
    /// Healthy tool-capable ZDR endpoints known for this model.
    pub zdr_endpoints: u16,
    /// Vetted OpenRouter endpoint tags pinned via `provider.only` when ZDR is on.
    pub zdr_only_tags: Vec<String>,
}

// Only the USD text rates and the documented UTC schedule are understood.
// Bound both units across every window. A request may cross midnight, or
// reach OpenRouter after the host's clock says a cheaper rate has begun.
fn rates(pricing: &Value, scheduled: bool) -> Option<(Usd, Usd)> {
    let input = Usd::charge(&pricing["prompt"])?;
    let output = Usd::charge(&pricing["completion"])?;
    if scheduled {
        let time = |v: &Value| v.as_u64().filter(|n| *n < 2400 && *n % 100 < 60);
        match (pricing.get("utc_start"), pricing.get("utc_end")) {
            (Some(start), Some(end)) if time(start)? != time(end)? => (),
            (None, None) if pricing.get("utc_days").is_some() => (),
            _ => return None,
        }
        if let Some(days) = pricing.get("utc_days") {
            let days = days.as_array()?;
            if !(1..=7).contains(&days.len())
                || !days.iter().all(|d| {
                    matches!(
                        d.as_str(),
                        Some(
                            "monday"
                                | "tuesday"
                                | "wednesday"
                                | "thursday"
                                | "friday"
                                | "saturday"
                                | "sunday"
                        )
                    )
                })
            {
                return None;
            }
        }
    }
    for (unit, price) in pricing.as_object()? {
        match unit.as_str() {
            "prompt" | "completion" => (),
            "input_cache_read" if Usd::charge(price)? <= input => (),
            "discount"
                if !scheduled
                    && price.is_number()
                    && price.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)) => {}
            "utc_start" | "utc_end" | "utc_days" if scheduled => (),
            "overrides" if !scheduled => (),
            "request" | "image" | "audio" | "web_search" | "internal_reasoning"
            | "input_cache_write"
                if Usd::charge(price)? == Usd::ZERO => {}
            _ => return None,
        }
    }
    Some((input, output))
}

pub fn ceilings(pricing: &Value) -> Option<(Usd, Usd)> {
    let (mut input, mut output) = rates(pricing, false)?;
    if let Some(entries) = pricing.get("overrides") {
        let windows = entries.as_array()?;
        if !(1..=64).contains(&windows.len()) {
            return None;
        }
        for entry in windows {
            let (prompt, completion) = rates(entry, true)?;
            input = input.max(prompt);
            output = output.max(completion);
        }
    }
    Some((input, output))
}

/// One healthy, tool-capable Zero Data Retention endpoint from `/api/v1/endpoints/zdr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZdrEndpoint {
    pub model_id: String,
    pub tag: String,
    pub context: u64,
    pub max_output: u64,
    pub input: Usd,
    pub output: Usd,
    pub strict: bool,
}

impl ZdrEndpoint {
    fn parse(item: &Value) -> Option<Self> {
        let model_id = item["model_id"].as_str().filter(|m| valid_model(m))?;
        let tag = item["tag"].as_str().filter(|t| valid_tag(t))?;
        match item.get("status") {
            None | Some(Value::Null) => {}
            Some(v) if v.as_i64() == Some(0) => {}
            _ => return None,
        }
        let has = |key: &str| {
            item["supported_parameters"]
                .as_array()
                .is_some_and(|p| p.iter().any(|s| s == key))
        };
        if !has("tools") || !has("max_tokens") {
            return None;
        }
        let context = item["context_length"].as_u64()?;
        if !(CONTEXT..=16_777_216).contains(&context) {
            return None;
        }
        let max_output = match item["max_completion_tokens"].as_u64() {
            Some(n) if n < OUTPUT => return None,
            Some(n) => n.min(MAX_OUTPUT),
            None => OUTPUT,
        };
        let (input, output) = ceilings(&item["pricing"])?;
        let strict = item.get("safety_retention") == Some(&Value::Bool(false));
        Some(Self {
            model_id: model_id.to_owned(),
            tag: tag.to_owned(),
            context,
            max_output,
            input,
            output,
            strict,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct ZdrDirectory(BTreeMap<String, Vec<ZdrEndpoint>>);

impl ZdrDirectory {
    pub fn parse(response: &Value) -> Option<Self> {
        let mut by_model: BTreeMap<String, Vec<ZdrEndpoint>> = BTreeMap::new();
        for item in response["data"].as_array()? {
            if let Some(ep) = ZdrEndpoint::parse(item) {
                by_model.entry(ep.model_id.clone()).or_default().push(ep);
            }
        }
        Some(Self(by_model))
    }

    pub fn endpoints(&self, model_id: &str) -> &[ZdrEndpoint] {
        self.0.get(model_id).map_or(&[], Vec::as_slice)
    }

    pub fn count(&self, model_id: &str) -> u16 {
        self.endpoints(model_id).len().min(usize::from(u16::MAX)) as u16
    }
}

impl Offer {
    fn parse(item: &Value) -> Option<Self> {
        let id = item["id"].as_str().filter(|m| valid_model(m))?;
        let canonical = item["canonical_slug"].as_str().filter(|m| valid_model(m))?;
        if vapor_core::choice::deepseek_flash(id) || vapor_core::choice::deepseek_flash(canonical) {
            return None;
        }
        let has = |key: &str| {
            item["supported_parameters"]
                .as_array()
                .is_some_and(|p| p.iter().any(|s| s == key))
        };
        let context = item["context_length"].as_u64()?;
        let max_output = match item["top_provider"]["max_completion_tokens"].as_u64() {
            Some(n) if n < OUTPUT => return None,
            Some(n) => n.min(MAX_OUTPUT),
            None => OUTPUT,
        };
        if !has("tools")
            || !has("max_tokens")
            || !(CONTEXT..=16_777_216).contains(&context)
            || !item["architecture"]["input_modalities"]
                .as_array()?
                .iter()
                .any(|v| v == "text")
            || item["architecture"]["output_modalities"]
                .as_array()?
                .as_slice()
                != [Value::from("text")]
        {
            return None;
        }
        let (input, output) = ceilings(&item["pricing"])?;
        // Reserve the catalog's entire input window, independent of tokenizer.
        // The outbound request carries matching unit price and output ceilings.
        let maximum = input.times(context)?.plus(output.times(max_output)?)?;
        if id.ends_with(":free") && maximum != Usd::ZERO {
            return None;
        }
        Some(Self {
            id: id.into(),
            canonical: canonical.into(),
            name: clean_display_name(item["name"].as_str(), id),
            open_weight: item["is_open_weight"] == true,
            reasoning: Reasoning::parse(&item["reasoning"]),
            context,
            max_output,
            input,
            output,
            maximum,
            zdr: false,
            strict_zdr: false,
            zdr_endpoints: 0,
            zdr_only_tags: Vec::new(),
        })
    }

    /// Derive a ZDR-bound offer pinned strictly to vetted ZDR endpoint tags.
    ///
    /// - If any `safety_retention: false` endpoint exists, only strict endpoints
    ///   enter the candidate pool so a cheaper `safety_retention: true` host
    ///   can never be routed when `strict_zdr` is reported true.
    /// - `provider.only` pins only the vetted tags whose prices fit `(input, output)`,
    ///   excluding unparsed endpoints with hidden charges (`input_cache_write`, etc.).
    /// - `context` takes the maximum across pinned endpoints (and the catalog) so
    ///   the hold never under-reserves, while `max_output` takes the minimum across
    ///   pinned endpoints so every pinned host accepts `max_tokens`.
    fn with_zdr(&self, endpoints: &[ZdrEndpoint]) -> Option<Self> {
        if endpoints.is_empty() {
            return None;
        }
        let strict_pool = endpoints.iter().any(|ep| ep.strict);
        let pool: Vec<&ZdrEndpoint> = endpoints
            .iter()
            .filter(|ep| !strict_pool || ep.strict)
            .collect();
        let best = pool
            .iter()
            .copied()
            .min_by_key(|ep| (Usd::weighted_cost(ep.input, ep.output), ep.output, ep.input))?;
        let input = self.input.max(best.input);
        let output = self.output.max(best.output);
        let mut fitting: Vec<&ZdrEndpoint> = pool
            .into_iter()
            .filter(|ep| ep.input <= input && ep.output <= output)
            .collect();
        fitting.sort_by_key(|ep| (Usd::weighted_cost(ep.input, ep.output), ep.tag.as_str()));
        let mut seen = BTreeSet::new();
        let mut pinned: Vec<&ZdrEndpoint> = Vec::new();
        for ep in fitting {
            if pinned.len() >= MAX_ZDR_TAGS {
                break;
            }
            if seen.insert(ep.tag.as_str()) {
                pinned.push(ep);
            }
        }
        if pinned.is_empty() {
            return None;
        }
        let context = self.context.max(pinned.iter().map(|ep| ep.context).max()?);
        let max_output = self
            .max_output
            .min(pinned.iter().map(|ep| ep.max_output).min()?);
        if !(CONTEXT..=16_777_216).contains(&context) || max_output < OUTPUT {
            return None;
        }
        let maximum = input.times(context)?.plus(output.times(max_output)?)?;
        if self.id.ends_with(":free") && maximum != Usd::ZERO {
            return None;
        }
        let zdr_only_tags: Vec<String> = pinned.iter().map(|ep| ep.tag.clone()).collect();
        Some(Self {
            id: self.id.clone(),
            canonical: self.canonical.clone(),
            name: self.name.clone(),
            open_weight: self.open_weight,
            reasoning: self.reasoning.clone(),
            context,
            max_output,
            input,
            output,
            maximum,
            zdr: true,
            strict_zdr: strict_pool,
            zdr_endpoints: endpoints.len().min(usize::from(u16::MAX)) as u16,
            zdr_only_tags,
        })
    }

    pub fn reviewed(&self) -> Option<&'static Reviewed> {
        REVIEWED
            .iter()
            .find(|model| self.id == model.id && self.canonical == model.canonical)
    }

    /// [limit.other-client] A catalog change cannot silently select a different
    /// release, raise the allowed rates, or relax the retention policy.
    pub fn allows_fallback(&self) -> bool {
        self.zdr
            && self.strict_zdr
            && self
                .reviewed()
                .is_some_and(|model| model.id == MISTRAL_FLASH.id)
            && Usd::per_million_limit(PaidFallback::MAX_INPUT).is_some_and(|max| self.input <= max)
            && Usd::per_million_limit(PaidFallback::MAX_OUTPUT)
                .is_some_and(|max| self.output <= max)
    }

    pub fn recognizes(&self, model: &str) -> bool {
        model == self.id || model == self.canonical
    }

    pub fn provider(&self) -> Value {
        let max_price = json!({
            "prompt": self.input.per_million(),
            "completion": self.output.per_million(),
            "request": "0",
            "image": "0",
            "audio": "0",
        });
        if self.zdr {
            json!({
                "zdr": true,
                "data_collection": "deny",
                "only": self.zdr_only_tags,
                "allow_fallbacks": false,
                "require_parameters": true,
                "max_price": max_price,
            })
        } else {
            json!({
                "allow_fallbacks": false,
                "require_parameters": true,
                "max_price": max_price,
            })
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog(BTreeMap<String, Offer>);

impl Catalog {
    pub fn parse(response: &Value) -> Option<Self> {
        let mut offers = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for item in response["data"].as_array()? {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            if !seen.insert(id) {
                offers.remove(id);
                continue;
            }
            if let Some(offer) = Offer::parse(item) {
                offers.insert(id.to_owned(), offer);
            }
        }
        Some(Self(offers))
    }

    /// Apply OpenRouter's ZDR directory. When `require_zdr` is true, models
    /// without a healthy tool-capable ZDR endpoint are removed and price/window
    /// ceilings and `provider.only` tags are derived from the vetted endpoints.
    /// When false (`--no-zdr`), all offers remain and ZDR counts are attached.
    pub fn apply_zdr(&self, zdr: &ZdrDirectory, require_zdr: bool) -> Self {
        let mut next = BTreeMap::new();
        for (id, offer) in &self.0 {
            let endpoints = zdr.endpoints(id);
            if require_zdr {
                if let Some(bound) = offer.with_zdr(endpoints) {
                    next.insert(id.clone(), bound);
                }
            } else {
                let mut copy = offer.clone();
                copy.zdr = false;
                copy.zdr_endpoints = zdr.count(id);
                copy.strict_zdr = endpoints.iter().any(|ep| ep.strict);
                copy.zdr_only_tags.clear();
                next.insert(id.clone(), copy);
            }
        }
        Self(next)
    }

    pub fn offers(&self) -> impl Iterator<Item = &Offer> {
        self.0.values()
    }

    pub fn get(&self, model: &str) -> Option<&Offer> {
        self.0.get(model)
    }

    pub fn reviewed(&self) -> impl Iterator<Item = &Offer> {
        REVIEWED.iter().filter_map(|model| {
            self.get(model.id)
                .filter(|offer| offer.canonical == model.canonical)
        })
    }

    /// Tool ceiling for OpenRouter models. Every tool-capable model in the
    /// catalog can use coding tools (`Review::Supervised`). The launcher
    /// decides which requests need confirmation in OpenCode.
    pub fn review(&self, model: &str) -> Review {
        if self.get(model).is_some() {
            Review::Supervised
        } else {
            Review::ReadOnly
        }
    }

    /// The named model, if its hold fits.
    pub fn affordable(&self, model: &str, available: Usd) -> Option<&Offer> {
        self.get(model).filter(|o| o.maximum <= available)
    }

    /// A listing can change behind a stable alias. A refresh can lower the
    /// rate or remove a choice. Even with unchanged or lower unit prices a
    /// larger context or output window must not expand past the launch offer,
    /// and a ZDR session can never lose ZDR or strict ZDR on refresh.
    pub fn within_selection(mut self, selected: &Self) -> Self {
        self.0.retain(|id, current| {
            selected.get(id).is_some_and(|approved| {
                current.canonical == approved.canonical
                    && current.zdr == approved.zdr
                    && (!approved.strict_zdr || current.strict_zdr)
                    && (!approved.zdr || !current.zdr_only_tags.is_empty())
                    && current.input <= approved.input
                    && current.output <= approved.output
                    && current.context <= approved.context
                    && current.max_output <= approved.max_output
                    && current.maximum <= approved.maximum
            })
        });
        self
    }
}

#[cfg(test)]
pub(crate) fn fixture(id: &str, price: &str) -> Value {
    json!({"id":id,"name":reviewed_by_id(id).map(|m| m.name).unwrap_or(id),
        "canonical_slug":reviewed_by_id(id).map(|m| m.canonical.to_owned()).unwrap_or_else(||format!("{id}-1")),
        "context_length":131072,"is_open_weight":true,
        "supported_parameters":["tools","max_tokens"], "pricing":{"prompt":price,"completion":"0.000001"},
        "architecture":{"input_modalities":["text"],"output_modalities":["text"]}})
}

#[cfg(test)]
pub(crate) fn zdr_fixture(
    id: &str,
    tag: &str,
    prompt: &str,
    completion: &str,
    strict: bool,
) -> Value {
    json!({
        "model_id": id,
        "tag": tag,
        "status": 0,
        "safety_retention": !strict,
        "context_length": 131072,
        "max_completion_tokens": 16384,
        "supported_parameters": ["tools", "max_tokens"],
        "pricing": { "prompt": prompt, "completion": completion, "discount": 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const KIMI: &str = KIMI_PRO.id;
    const GLM: &str = "z-ai/glm-5.3-flash";
    const MISTRAL: &str = "mistralai/mistral-5-flash";

    // [limit.other-client] A provider must rule out safety logging explicitly.
    #[test]
    fn fallback_requires_strict_retention_on_every_selected_endpoint() {
        let raw = Catalog::parse(&json!({"data":[fixture(MISTRAL, "1e-7")]})).unwrap();
        for safety in [Some(false), Some(true), None] {
            let mut item = zdr_fixture(MISTRAL, "mistral/zdr", "1e-7", "3e-7", true);
            if let Some(value) = safety {
                item["safety_retention"] = json!(value);
            } else {
                item.as_object_mut().unwrap().remove("safety_retention");
            }
            let directory = ZdrDirectory::parse(&json!({"data":[item]})).unwrap();
            let catalog = raw.apply_zdr(&directory, true);
            assert_eq!(
                catalog.get(MISTRAL).unwrap().allows_fallback(),
                safety == Some(false)
            );
        }
    }

    // [prompt.models] The full search and direct starts use this same catalog.
    #[test]
    fn deepseek_flash_is_absent_even_under_an_alias() {
        let mut alias = fixture("lab/alias", "1e-7");
        alias["canonical_slug"] = json!("deepseek/deepseek-v4.1-flash-20261214");
        let catalog = Catalog::parse(&json!({"data": [
            fixture("deepseek/deepseek-v4.1-flash-1214", "1e-7"),
            fixture("deepseek/deepseek-v4-flash", "1e-7"),
            alias,
            fixture("deepseek/deepseek-v4-pro", "1e-7"),
            fixture(MISTRAL, "1e-7")
        ]}))
        .unwrap();
        assert_eq!(
            catalog.offers().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            ["deepseek/deepseek-v4-pro", MISTRAL]
        );
        assert!(reviewed_by_id("deepseek/deepseek-v4.1-flash-1214").is_none());
    }

    fn scheduled() -> Value {
        let mut item = fixture(GLM, "0.00000015");
        item["context_length"] = json!(1048576);
        item["pricing"] = json!({
            "prompt":"0.00000015","completion":"0.0000006","input_cache_read":"0.000000003",
            "overrides":[
                {"utc_days":["saturday","sunday"],"prompt":"1.5e-7","completion":"6e-7"},
                {"utc_days":["monday","tuesday","wednesday","thursday","friday"],
                 "utc_start":100,"utc_end":400,"prompt":"3e-7","completion":"1.2e-6","input_cache_read":"6e-9"},
                {"utc_days":["thursday"],"utc_start":1000,"utc_end":0,"prompt":"1.5e-7","completion":"6e-7"}
            ]
        });
        item
    }

    #[test]
    fn reserve_peak_rates_across_schedule_changes() {
        let item = scheduled();
        let catalog = Catalog::parse(&json!({"data":[item.clone()]})).unwrap();
        let offer = catalog.get(GLM).unwrap();
        assert_eq!(offer.provider()["max_price"]["prompt"], "0.300");
        assert_eq!(offer.provider()["max_price"]["completion"], "1.200");
        assert!(offer.provider().get("zdr").is_none());
        assert_eq!(offer.maximum.precise(), "$0.319488000");
        assert!(
            catalog
                .affordable(GLM, Usd::budget("0.31").unwrap())
                .is_none()
        );
        assert_eq!(catalog.affordable(GLM, offer.maximum), Some(offer));
        let mut changed = item;
        changed["pricing"]["overrides"][0]["completion"] = json!("0.000001201");
        let refreshed = Catalog::parse(&json!({"data":[changed]})).unwrap();
        assert!(refreshed.within_selection(&catalog).get(GLM).is_none());
    }

    #[test]
    fn unrecognized_price_conditions_do_not_admit_an_offer() {
        let mut item = scheduled();
        for (field, bad) in [
            ("prompt", json!("-1")),
            ("completion", Value::Null),
            ("input_cache_read", json!("4e-7")),
            ("utc_start", json!(160)),
            ("utc_end", json!(2400)),
            ("utc_end", json!(100)),
            ("utc_days", json!(["mo"])),
            ("utc_start", Value::Null),
            ("utc_days", json!([])),
            ("request", json!("1")),
            ("min_prompt_tokens", json!(0)),
            ("overrides", json!([])),
            ("discount", json!(0.1)),
            ("new_unit", json!(0)),
        ] {
            let entry = &mut item["pricing"]["overrides"][1];
            let saved = entry.clone();
            entry[field] = bad;
            assert!(Offer::parse(&item).is_none(), "{field}");
            item["pricing"]["overrides"][1] = saved;
        }
        item["pricing"]["overrides"] =
            Value::Array(vec![item["pricing"]["overrides"][1].clone(); 65]);
        assert!(Offer::parse(&item).is_none());

        // Top-level discount accepts [0, 1] numbers only.
        for bad in [json!(-0.1), json!(1.01), json!("0.1"), Value::Null] {
            let mut disc = fixture(MISTRAL, "1e-7");
            disc["pricing"]["discount"] = bad;
            assert!(Offer::parse(&disc).is_none());
        }
        for good in [json!(0), json!(0.25), json!(1.0)] {
            let mut disc = fixture(MISTRAL, "1e-7");
            disc["pricing"]["discount"] = good;
            assert!(Offer::parse(&disc).is_some());
        }
    }

    #[test]
    fn curated_revisions_match_exact_canonicals_and_tool_offers_are_supervised() {
        let mut altered = fixture(KIMI, "2e-7");
        altered["canonical_slug"] = json!("moonshotai/other");
        let mut closed = fixture("openai/gpt-6-luna", "1e-7");
        closed["is_open_weight"] = json!(false);
        let catalog = Catalog::parse(&json!({"data":[
            altered, fixture(GLM, "1e-7"), closed
        ]}))
        .unwrap();
        assert_eq!(
            catalog
                .reviewed()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            vec![GLM]
        );
        assert_eq!(catalog.review(GLM), Review::Supervised);
        assert_eq!(catalog.review(KIMI), Review::Supervised);
        assert_eq!(catalog.review("openai/gpt-6-luna"), Review::Supervised);
        assert!(!catalog.get("openai/gpt-6-luna").unwrap().open_weight);
        assert_eq!(catalog.review("missing/model"), Review::ReadOnly);
    }

    #[test]
    fn zdr_pins_only_vetted_strict_tags_and_reconciles_price_context_and_output() {
        let catalog = Catalog::parse(&json!({"data":[
            fixture(MISTRAL, "0.000000084"),
            fixture(KIMI, "0.000000192"),
        ]}))
        .unwrap();
        // Mistral has:
        // - strict endpoint A: higher prompt ($0.105/M), 262k context, 4096 max_output
        // - strict endpoint B: same price, 131k context, 16384 max_output
        // - cheaper non-strict endpoint C (safety_retention=true): MUST NOT enter provider.only!
        // - unvetted endpoint D with non-zero input_cache_write: MUST NOT enter provider.only!
        let mut ep_a = zdr_fixture(
            MISTRAL,
            "mistral/strict-a",
            "0.000000105",
            "0.000000300",
            true,
        );
        ep_a["context_length"] = json!(262_144);
        ep_a["max_completion_tokens"] = json!(4_096);
        let mut ep_b = zdr_fixture(
            MISTRAL,
            "mistral/strict-b",
            "0.000000105",
            "0.000000300",
            true,
        );
        ep_b["context_length"] = json!(131_072);
        ep_b["max_completion_tokens"] = json!(16_384);
        let ep_non_strict = zdr_fixture(
            MISTRAL,
            "cheap/non-strict",
            "0.000000050",
            "0.000000100",
            false,
        );
        let mut ep_hidden_fee = zdr_fixture(
            MISTRAL,
            "fee/cache-write",
            "0.000000050",
            "0.000000100",
            true,
        );
        ep_hidden_fee["pricing"]["input_cache_write"] = json!("0.0000005");

        let zdr = ZdrDirectory::parse(&json!({"data":[
            ep_a,
            ep_b,
            ep_non_strict,
            ep_hidden_fee,
            // Unhealthy or non-tool endpoints for Kimi are ignored.
            {"model_id": KIMI, "tag": "bad/down", "status": -1, "context_length": 131072,
             "supported_parameters": ["tools", "max_tokens"],
             "pricing": {"prompt": "0.0000001", "completion": "0.000001"}},
            {"model_id": KIMI, "tag": "bad/notools", "status": 0, "context_length": 131072,
             "supported_parameters": ["max_tokens"],
             "pricing": {"prompt": "0.0000001", "completion": "0.000001"}},
        ]}))
        .unwrap();

        let required = catalog.apply_zdr(&zdr, true);
        assert!(required.get(KIMI).is_none());
        let mistral = required.get(MISTRAL).unwrap();
        assert!(mistral.zdr);
        assert!(mistral.strict_zdr);
        // Only the two strict fee-clean tags are pinned; non-strict and hidden-fee are excluded.
        assert_eq!(
            mistral.zdr_only_tags,
            vec!["mistral/strict-a", "mistral/strict-b"]
        );
        assert_eq!(
            mistral.provider()["only"],
            json!(["mistral/strict-a", "mistral/strict-b"])
        );
        assert_eq!(mistral.provider()["zdr"], json!(true));
        assert_eq!(mistral.provider()["data_collection"], json!("deny"));
        assert_eq!(mistral.provider()["max_price"]["prompt"], "0.105");
        assert_eq!(mistral.provider()["max_price"]["completion"], "1.000");
        // Context takes the max (262k) so hold never under-reserves; max_output takes the min (4096)
        // so every pinned endpoint supports max_tokens.
        assert_eq!(mistral.context, 262_144);
        assert_eq!(mistral.max_output, 4_096);

        let relaxed = catalog.apply_zdr(&zdr, false);
        assert!(relaxed.get(KIMI).is_some());
        assert!(!relaxed.get(MISTRAL).unwrap().zdr);
        assert!(
            relaxed
                .get(MISTRAL)
                .unwrap()
                .provider()
                .get("only")
                .is_none()
        );
    }

    #[test]
    fn refresh_rejects_zdr_downgrade_or_price_and_revision_changes() {
        let raw =
            Catalog::parse(&json!({"data":[fixture(GLM,"2e-7"),fixture(KIMI,"2e-7")]})).unwrap();
        let zdr = ZdrDirectory::parse(&json!({"data":[
            zdr_fixture(GLM, "glm/strict", "2e-7", "1e-6", true),
            zdr_fixture(KIMI, "kimi/strict", "2e-7", "1e-6", true),
        ]}))
        .unwrap();
        let approved = raw.apply_zdr(&zdr, true);

        // Dropping ZDR or losing strict ZDR fails refresh validation.
        let non_zdr = raw.apply_zdr(&zdr, false);
        assert!(non_zdr.within_selection(&approved).get(GLM).is_none());

        let loose_zdr = ZdrDirectory::parse(&json!({"data":[
            zdr_fixture(GLM, "glm/loose", "2e-7", "1e-6", false),
        ]}))
        .unwrap();
        let downgraded = raw.apply_zdr(&loose_zdr, true);
        assert!(downgraded.within_selection(&approved).get(GLM).is_none());

        for (key, value) in [
            ("canonical_slug", json!("z-ai/new-revision")),
            ("pricing", json!({"prompt":"1e-7","completion":"2e-6"})),
            ("pricing", json!({"prompt":"3e-7","completion":"1e-7"})),
            ("context_length", json!(262144)),
        ] {
            let mut changed = fixture(GLM, "2e-7");
            changed[key] = value;
            let current = Catalog::parse(&json!({"data":[
                changed, fixture(KIMI,"1e-7"), fixture(MISTRAL,"1e-7")
            ]}))
            .unwrap()
            .within_selection(&raw);
            assert_eq!(current.offers().count(), 1);
            assert!(current.affordable(GLM, Usd::MAX).is_none());
            assert!(
                current.affordable(KIMI, Usd::MAX).unwrap().input < raw.get(KIMI).unwrap().input
            );
        }
    }

    #[test]
    fn refresh_rejects_context_or_output_expansion_even_without_hold_increase() {
        let mut free = fixture("lab/model:free", "0");
        free["pricing"]["completion"] = json!("0");
        let paid = fixture(GLM, "2e-7");
        let approved = Catalog::parse(&json!({"data":[free.clone(), paid.clone()]})).unwrap();

        let mut free_wider_context = free.clone();
        free_wider_context["context_length"] = json!(262_144);
        let mut free_wider_output = free;
        free_wider_output["top_provider"] = json!({"max_completion_tokens": 16_384});

        let mut paid_wider_context = paid.clone();
        paid_wider_context["pricing"]["prompt"] = json!("5e-8");
        paid_wider_context["context_length"] = json!(262_144);
        let mut paid_wider_output = paid;
        paid_wider_output["pricing"]["prompt"] = json!("5e-8");
        paid_wider_output["pricing"]["completion"] = json!("1e-7");
        paid_wider_output["top_provider"] = json!({"max_completion_tokens": 16_384});

        for expanded in [
            free_wider_context,
            free_wider_output,
            paid_wider_context,
            paid_wider_output,
        ] {
            let id = expanded["id"].as_str().unwrap().to_owned();
            let current = Catalog::parse(&json!({"data":[expanded]}))
                .unwrap()
                .within_selection(&approved);
            assert!(current.get(&id).is_none(), "{id}");
        }
    }

    #[test]
    fn unknown_prices_modifiers_and_malformed_offers_are_not_routes() {
        let mut base = fixture("example/model", "1e-7");
        for (key, bad) in [
            ("supported_parameters", json!(["max_tokens"])),
            (
                "pricing",
                json!({"prompt":"1","completion":"1","request":1}),
            ),
            (
                "pricing",
                json!({"prompt":"0","completion":"0","overrides":[]}),
            ),
            ("context_length", json!(0)),
            ("id", json!("openrouter/auto")),
            ("id", json!("vapor/auto")),
            ("id", json!("a/x:free")),
            ("id", json!("a/x\u{1b}[2J")),
        ] {
            let saved = base[key].take();
            base[key] = bad;
            assert!(Offer::parse(&base).is_none(), "{key}");
            base[key] = saved;
        }
        assert!(
            Catalog::parse(&json!({"data":[base,base]}))
                .unwrap()
                .offers()
                .next()
                .is_none()
        );
    }

    proptest! {
        #[test]
        fn the_catalog_cannot_invent_an_effort_or_enable_persistent_by_name(
            labels in prop::collection::vec(".{0,24}", 0..12),
            required in any::<bool>(),
        ) {
            let mut offered = labels;
            offered.extend(["none", "high", "high", "persistent"].map(str::to_owned));
            let info = json!({"mandatory": required, "supported_efforts": offered});
            let parsed = Reasoning::parse(&info);
            prop_assert!(!parsed.persistent);
            prop_assert_eq!(parsed.efforts.contains(&"none"), !required);
            prop_assert!(parsed.efforts.contains(&"high"));
            prop_assert!(!parsed.efforts.contains(&"persistent"));
            prop_assert_eq!(parsed.efforts.len(), parsed.efforts.iter().collect::<BTreeSet<_>>().len());
            for label in parsed.efforts {
                prop_assert!(label.bytes().all(|b| b.is_ascii_lowercase()));
                prop_assert!(offered.iter().any(|s| s == label));
            }
        }

        #[test]
        fn a_hold_covers_each_allowed_utc_rate(
            rates in prop::collection::vec((1u32..10_000, 1u32..50_000), 1..=10)
        ) {
            let mut item = scheduled();
            item["pricing"]["overrides"] = Value::Array(rates.iter().map(|(i,o)| json!({
                "utc_start":600, "utc_end":1000,
                "prompt":format!("{i}e-9"), "completion":format!("{o}e-9")
            })).collect());
            let offer = Offer::parse(&item).unwrap();
            let mut high = (150, 600);
            for &(input, output) in &rates {
                high.0 = high.0.max(input);
                high.1 = high.1.max(output);
            }
            let nano = u64::from(high.0) * 1048576 + u64::from(high.1) * OUTPUT;
            prop_assert_eq!(offer.maximum, Usd::charge(&json!(format!("{nano}e-9"))).unwrap());
        }

        #[test]
        fn model_identifiers_are_two_terminal_safe_segments(s in ".{0,170}") {
            if valid_model(&s) {
                prop_assert_eq!(s.split('/').count(),2);
                prop_assert!(s.is_ascii() && !s.trim_end_matches(":free").contains(['\n','\r',' ',':','\\','?','#','&','%']));
            }
        }
    }
}
