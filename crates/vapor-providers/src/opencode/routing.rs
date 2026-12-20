// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only the connection and mode a person selected can supply a turn. A route
//! selects a model. It confers no authority to accept a tool or continue a run.

use super::{allowance::Usd, benchmarks, request::Review};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use vapor_core::mission_routing::classify;
use vapor_proto::{dispatch::ModelChoice, missions::WorkClass};

pub const CONTEXT: u64 = 65_536;
pub const OUTPUT: u64 = 4_096;
pub const AUTO: &str = "vapor/auto";

/// The same bracket used by hosted sessions, with a separate billing path.
/// A ranking never authorizes a tool, a continuation, or subscription fallback.
#[derive(Debug, Clone, Copy)]
pub struct Recommendation {
    pub id: &'static str,
    pub name: &'static str,
    pub canonical: &'static str,
    pub tier: ModelChoice,
    pub work: WorkClass,
    // The tier narrows selection. Review is a separate decision for this
    // specific release, even when its position in the ranking changes.
    review: Review,
}

impl Recommendation {
    pub fn terminal_bench(&self) -> Option<&'static benchmarks::Run> {
        benchmarks::default_run(self.id, self.canonical)
    }
}

// 2026-12-19. Top three open weights on Artificial Analysis v5.1.
// Compare FrontierCode 2 and Terminal-Bench 4.1 with hosted peers in
// the same evaluation. AI Charts measures the native agents separately.
// None reached the Standard group on repository changes.
// https://artificialanalysis.ai/leaderboards/models
// https://aicharts.io/agents
pub const DEFAULTS: [Recommendation; 3] = [
    Recommendation {
        id: "moonshotai/kimi-k3.1-pro",
        name: "Kimi K3.1 Pro",
        canonical: "moonshotai/kimi-k3.1-pro-20261023",
        tier: ModelChoice::Light,
        work: WorkClass::Taste,
        review: Review::Supervised,
    },
    Recommendation {
        id: "deepseek/deepseek-v4.1-flash-1214",
        name: "DeepSeek V4.1 Flash 1214",
        canonical: "deepseek/deepseek-v4.1-flash-20261214",
        tier: ModelChoice::Light,
        work: WorkClass::Complex,
        review: Review::Supervised,
    },
    Recommendation {
        id: "mistralai/mistral-5-flash",
        name: "Mistral 5 Flash",
        canonical: "mistralai/mistral-5-flash-20261217",
        tier: ModelChoice::Light,
        work: WorkClass::Routine,
        review: Review::Supervised,
    },
];

pub fn valid_model(id: &str) -> bool {
    let id = id.strip_suffix(":free").unwrap_or(id);
    id.len() <= 160
        && id.split_once('/').is_some_and(|(org, name)| {
            !matches!(org, "openrouter" | "vapor")
                && [org, name].iter().all(|s| {
                    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                })
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub id: String,
    pub canonical: String,
    pub input: Usd,
    pub output: Usd,
    pub maximum: Usd,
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

fn ceilings(pricing: &Value) -> Option<(Usd, Usd)> {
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

impl Offer {
    fn parse(item: &Value) -> Option<Self> {
        let id = item["id"].as_str().filter(|m| valid_model(m))?;
        let canonical = item["canonical_slug"].as_str().filter(|m| valid_model(m))?;
        let has = |key: &str| {
            item["supported_parameters"]
                .as_array()
                .is_some_and(|p| p.iter().any(|s| s == key))
        };
        let context = item["context_length"].as_u64()?;
        if item["is_open_weight"] != true
            || !has("tools")
            || !has("max_tokens")
            || !(CONTEXT..=16_777_216).contains(&context)
            || item["top_provider"]["max_completion_tokens"]
                .as_u64()
                .is_some_and(|n| n < OUTPUT)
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
        let maximum = input.times(context)?.plus(output.times(OUTPUT)?)?;
        if id.ends_with(":free") && maximum != Usd::ZERO {
            return None;
        }
        Some(Self {
            id: id.into(),
            canonical: canonical.into(),
            input,
            output,
            maximum,
        })
    }

    pub fn recommendation(&self) -> Option<&'static Recommendation> {
        DEFAULTS
            .iter()
            .find(|model| self.id == model.id && self.canonical == model.canonical)
    }

    pub fn terminal_bench(&self) -> Option<&'static benchmarks::Run> {
        self.recommendation()?.terminal_bench()
    }

    pub fn recognizes(&self, model: &str) -> bool {
        model == self.id || model == self.canonical
    }

    pub fn provider(&self) -> Value {
        json!({
            "allow_fallbacks": false, "require_parameters": true,
            "max_price":{"prompt":self.input.per_million(), "completion":self.output.per_million(),
                         "request":"0","image":"0","audio":"0"}
        })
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

    pub fn offers(&self) -> impl Iterator<Item = &Offer> {
        self.0.values()
    }

    pub fn get(&self, model: &str) -> Option<&Offer> {
        self.0.get(model)
    }

    pub fn automatic(&self) -> impl Iterator<Item = &Offer> {
        DEFAULTS.iter().filter_map(|model| {
            self.get(model.id)
                .filter(|offer| offer.canonical == model.canonical)
        })
    }

    /// OpenCode sets one tool policy at launch for every later request.
    /// Use the weakest permissions in the confirmed selection. A manual
    /// pin restricts the selection to exactly one offer.
    pub fn review(&self, pin: Option<&str>) -> Review {
        let permitted = |offer: &Offer| {
            offer
                .recommendation()
                .is_some_and(|m| m.review == Review::Supervised)
        };
        let supervised = match pin {
            Some(id) => self.get(id).is_some_and(permitted),
            None => !self.0.is_empty() && self.offers().all(permitted),
        };
        if supervised {
            Review::Supervised
        } else {
            Review::ReadOnly
        }
    }

    /// Apply the requested subscription-style constraint before preview.
    /// An empty tier cannot fall back to another tier or a different source.
    // spec[impl routing.filter.extra-billing]
    pub fn for_choice(mut self, choice: ModelChoice) -> Self {
        self.0.retain(|_, offer| {
            offer
                .recommendation()
                .is_some_and(|m| choice == ModelChoice::Auto || m.tier == choice)
        });
        self
    }

    /// Narrow Auto to evaluated revisions. Catalog scores and unmeasured models
    /// cannot satisfy an explicit minimum.
    pub fn for_terminal_score(mut self, percent: u8) -> Self {
        self.0.retain(|_, offer| {
            offer
                .terminal_bench()
                .is_some_and(|run| run.meets_minimum(percent))
        });
        self
    }

    /// Only the eligible models displayed at confirmation enter the session.
    /// Dispatch can narrow this set when spending or account limits change.
    // spec[impl routing.filter.extra-billing]
    pub fn auto_pool(mut self, funds: Usd) -> Self {
        self.0
            .retain(|_, offer| offer.recommendation().is_some() && offer.maximum <= funds);
        self
    }

    /// A listing can change behind a stable alias. A refresh can lower the
    /// rate or remove a choice. Even with unchanged unit prices a larger
    /// context window must not increase the hold shown at launch.
    pub fn within_selection(mut self, selected: &Self) -> Self {
        self.0.retain(|id, current| {
            selected.get(id).is_some_and(|approved| {
                current.canonical == approved.canonical
                    && current.input <= approved.input
                    && current.output <= approved.output
                    && current.maximum <= approved.maximum
            })
        });
        self
    }

    /// Select for each request. Never read the assistant or tool output as
    /// instructions for the router. An explicit pin cannot silently fall back.
    // spec[impl routing.filter.extra-billing]
    pub fn choose(&self, pin: Option<&str>, prompt: &str, available: Usd) -> Option<&Offer> {
        if let Some(model) = pin {
            return self.get(model).filter(|o| o.maximum <= available);
        }
        self.for_class(classify(prompt), available)
    }

    pub fn for_class(&self, class: WorkClass, available: Usd) -> Option<&Offer> {
        self.automatic()
            .filter(|offer| offer.maximum <= available)
            .min_by_key(|offer| {
                let preferred = offer.recommendation().is_some_and(|m| m.work == class);
                (!preferred, offer.maximum)
            })
    }
}

#[cfg(test)]
pub(crate) fn fixture(id: &str, price: &str) -> Value {
    json!({"id":id,"canonical_slug":DEFAULTS.iter().find(|m| m.id == id).map(|m| m.canonical.to_owned()).unwrap_or_else(||format!("{id}-1")), "context_length":131072,"is_open_weight":true,
        "supported_parameters":["tools","max_tokens"], "pricing":{"prompt":price,"completion":"0.000001"},
        "architecture":{"input_modalities":["text"],"output_modalities":["text"]}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const KIMI: &str = "moonshotai/kimi-k3.1-pro";
    const DEEPSEEK: &str = "deepseek/deepseek-v4.1-flash-1214";
    const MISTRAL: &str = "mistralai/mistral-5-flash";

    fn scheduled() -> Value {
        let mut item = fixture(DEEPSEEK, "0.00000015");
        item["context_length"] = json!(1048576);
        item["canonical_slug"] = json!("deepseek/deepseek-v4.1-flash-20261214");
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
    fn benchmark_filter_is_optional_and_missing_or_changed_revisions_cannot_match() {
        let mut mistral = fixture(MISTRAL, "0.0000001");
        mistral["benchmarks"] = json!({"terminal_bench":100});
        let mut rotated_kimi = fixture(KIMI, "0.0000002");
        rotated_kimi["canonical_slug"] = json!("moonshotai/kimi-k3.1-pro-next");
        let catalog = |kimi| {
            Catalog::parse(&json!({"data": [
                kimi, fixture(DEEPSEEK, "0.0000002"), mistral
            ]}))
            .unwrap()
        };
        let original = catalog(fixture(KIMI, "0.0000002"));
        let ids = |c: Catalog| c.automatic().map(|o| o.id.clone()).collect::<Vec<_>>();

        assert_eq!(ids(original.clone()), [KIMI, DEEPSEEK, MISTRAL]);
        for minimum in [0, 55, 56] {
            assert_eq!(
                ids(original.clone().for_terminal_score(minimum)),
                [KIMI, DEEPSEEK]
            );
        }
        assert_eq!(ids(original.clone().for_terminal_score(57)), [KIMI]);
        assert!(ids(original.clone().for_terminal_score(60)).is_empty());
        let refreshed = catalog(rotated_kimi);
        assert_eq!(ids(refreshed.clone().for_terminal_score(55)), [DEEPSEEK]);
        assert!(
            refreshed
                .within_selection(&original.for_terminal_score(57))
                .choose(None, "fix spelling", Usd::MAX)
                .is_none()
        );
    }

    #[test]
    fn reserve_peak_rates_across_schedule_changes() {
        let item = scheduled();
        let catalog = Catalog::parse(&json!({"data":[item]})).unwrap();
        let offer = catalog.get(DEEPSEEK).unwrap();
        assert_eq!(offer.provider()["max_price"]["prompt"], "0.300");
        assert_eq!(offer.provider()["max_price"]["completion"], "1.200");
        assert_eq!(offer.maximum.precise(), "$0.319488000");
        assert!(
            catalog
                .choose(None, "diagnose", Usd::budget("0.31").unwrap())
                .is_none()
        );
        assert_eq!(catalog.choose(None, "diagnose", offer.maximum), Some(offer));
        let mut changed = item;
        changed["pricing"]["overrides"][0]["completion"] = json!("0.000001201");
        let refreshed = Catalog::parse(&json!({"data":[changed]})).unwrap();
        assert!(refreshed.within_selection(&catalog).get(DEEPSEEK).is_none());
    }

    #[test]
    fn recommendations_are_three_exact_revisions_in_a_larger_catalog() {
        let mut kimi = fixture(KIMI, "2e-7");
        kimi["canonical_slug"] = json!("moonshotai/kimi-k3.1-pro-20261023");
        let mut mistral = fixture(MISTRAL, "1e-7");
        mistral["canonical_slug"] = json!("mistralai/mistral-5-flash-20261217");
        let mut old = fixture("qwen/qwen3-coder-next", "0");
        old["canonical_slug"] = json!("qwen/qwen3-coder-next-2025-02-03");
        let catalog = Catalog::parse(
            &json!({"data":[old,mistral,scheduled(),kimi,fixture("new/alias","0")]}),
        )
        .unwrap();
        let ids: Vec<_> = catalog.automatic().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [KIMI, DEEPSEEK, MISTRAL]);
        for (text, id) in [
            ("fix spelling", MISTRAL),
            ("investigate concurrency", DEEPSEEK),
            ("write release notes", KIMI),
        ] {
            assert_eq!(catalog.choose(None, text, Usd::MAX).unwrap().id, id);
        }
        assert!(
            catalog
                .choose(None, "investigate concurrency", Usd::ZERO)
                .is_none()
        );
        assert_eq!(
            catalog
                .clone()
                .for_choice(ModelChoice::Light)
                .offers()
                .count(),
            3
        );
        for choice in [
            ModelChoice::Standard,
            ModelChoice::Frontier,
            ModelChoice::Sonnet,
        ] {
            assert_eq!(catalog.clone().for_choice(choice).offers().count(), 0);
        }
        assert_eq!(catalog.auto_pool(Usd::MAX).offers().count(), 3);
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
    }

    #[test]
    fn open_weights_share_light_with_the_hosted_coding_families() {
        use vapor_core::mission_routing::{MissionRoutingPreferences, ModelFamily::*};
        for model in DEFAULTS {
            assert_eq!(model.tier, ModelChoice::Light);
            assert_eq!(
                MissionRoutingPreferences::default().choice_order(model.work, model.tier),
                [Sonnet, Terra, Hydrogen]
            );
        }
    }

    #[test]
    fn refresh_preserves_revision_unit_prices_and_the_confirmed_hold_ceiling() {
        let approved =
            Catalog::parse(&json!({"data":[fixture(DEEPSEEK,"2e-7"),fixture(KIMI,"2e-7")]}))
                .unwrap();
        for (key, value) in [
            ("canonical_slug", json!("deepseek/new-revision")),
            ("pricing", json!({"prompt":"1e-7","completion":"2e-6"})),
            ("pricing", json!({"prompt":"3e-7","completion":"1e-7"})),
            ("context_length", json!(262144)),
        ] {
            let mut changed = fixture(DEEPSEEK, "2e-7");
            changed[key] = value;
            let current = Catalog::parse(&json!({"data":[
                changed, fixture(KIMI,"1e-7"), fixture(MISTRAL,"1e-7")
            ]}))
            .unwrap()
            .within_selection(&approved);
            assert_eq!(current.offers().count(), 1);
            assert!(current.choose(Some(DEEPSEEK), "test", Usd::MAX).is_none());
            let offer = current
                .choose(None, "investigate concurrency", Usd::MAX)
                .unwrap();
            assert_eq!(offer.id, KIMI);
            assert!(offer.input < approved.get(KIMI).unwrap().input);
        }
    }

    #[test]
    fn preview_and_routing_share_the_eligible_subset() {
        let catalog =
            Catalog::parse(&json!({"data":[fixture(DEEPSEEK,"2e-7"),fixture(KIMI,"1e-7")]}))
                .unwrap();
        let funds = Usd::budget("1").unwrap();
        for (class, text, id) in [
            (WorkClass::Routine, "fix spelling", KIMI),
            (WorkClass::Complex, "investigate concurrency", DEEPSEEK),
            (WorkClass::Taste, "write release notes", KIMI),
        ] {
            let choice = catalog.for_class(class, funds).unwrap();
            assert_eq!(choice.id, id);
            assert_eq!(catalog.choose(None, text, funds), Some(choice));
            assert!(catalog.for_class(class, Usd::ZERO).is_none());
        }
    }

    #[test]
    fn class_budget_and_manual_pin_intersect() {
        let c = Catalog::parse(
            &json!({"data":[fixture(MISTRAL,"1e-7"),fixture(DEEPSEEK,"1e-6"),
              fixture(KIMI,"2e-7"),fixture("small/experimental","0")]}),
        )
        .unwrap();
        let full = Usd::budget("1").unwrap();
        for (text, id) in [
            ("fix spelling", MISTRAL),
            ("investigate concurrency", DEEPSEEK),
            ("write release notes", KIMI),
        ] {
            assert_eq!(c.choose(None, text, full).unwrap().id, id);
        }
        let remaining = Usd::budget("0.02").unwrap();
        assert_eq!(c.choose(None, "diagnose", remaining).unwrap().id, MISTRAL);
        assert!(c.choose(Some(DEEPSEEK), "diagnose", remaining).is_none());
        assert_eq!(c.automatic().count(), 3);
        assert_eq!(c.offers().count(), 4);
        let o = c.get(MISTRAL).unwrap();
        assert_eq!(o.provider()["max_price"]["prompt"], "0.100");
        assert_eq!(o.maximum.precise(), "$0.017203200");
        assert!(o.recognizes(&o.canonical));
        assert!(!o.recognizes("fake/auto"));
    }

    #[test]
    fn a_top_up_cannot_add_a_model_to_a_running_session() {
        let catalog =
            Catalog::parse(&json!({"data":[fixture(MISTRAL,"1e-7"),fixture(DEEPSEEK,"1e-6")]}))
                .unwrap();
        let launch = catalog.auto_pool(Usd::budget("0.02").unwrap());
        assert!(launch.get(DEEPSEEK).is_none());
        assert_eq!(
            launch
                .choose(None, "investigate concurrency", Usd::MAX)
                .unwrap()
                .id,
            MISTRAL
        );
        assert!(launch.choose(None, "fix spelling", Usd::ZERO).is_none());
    }

    #[test]
    fn an_alias_that_changes_revision_requires_a_manual_choice() {
        let id = MISTRAL;
        let mut item = fixture(id, "1e-7");
        item["canonical_slug"] = json!("mistralai/mistral-5-flash-new");
        let catalog = Catalog::parse(&json!({"data":[item]})).unwrap();
        assert!(catalog.automatic().next().is_none());
        assert!(catalog.choose(None, "routine", Usd::MAX).is_none());
        assert!(catalog.choose(Some(id), "routine", Usd::MAX).is_some());
    }

    #[test]
    fn unknown_prices_modifiers_and_malformed_offers_are_not_routes() {
        let mut base = fixture("example/model", "1e-7");
        for (key, bad) in [
            ("is_open_weight", json!(false)),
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
