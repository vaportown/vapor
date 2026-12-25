// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The person names the model. A price listing confers no authority to accept
//! a tool or continue a run.

use super::{allowance::Usd, request::Review};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const CONTEXT: u64 = 65_536;
pub const OUTPUT: u64 = 4_096;
pub const MAX_OUTPUT: u64 = 16_384;

/// A release that was reviewed for tools that edit by approval. Any other
/// model reads only, even under the same name.
#[derive(Debug, Clone, Copy)]
pub struct Reviewed {
    pub id: &'static str,
    pub name: &'static str,
    pub canonical: &'static str,
}

pub const REVIEWED: [Reviewed; 3] = [
    Reviewed {
        id: "moonshotai/kimi-k3.1-pro",
        name: "Kimi K3.1 Pro",
        canonical: "moonshotai/kimi-k3.1-pro-20261023",
    },
    Reviewed {
        id: "deepseek/deepseek-v4.1-flash-1214",
        name: "DeepSeek V4.1 Flash 1214",
        canonical: "deepseek/deepseek-v4.1-flash-20261214",
    },
    Reviewed {
        id: "mistralai/mistral-5-flash",
        name: "Mistral 5 Flash",
        canonical: "mistralai/mistral-5-flash-20261217",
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
    pub context: u64,
    pub max_output: u64,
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
        let max_output = match item["top_provider"]["max_completion_tokens"].as_u64() {
            Some(n) if n < OUTPUT => return None,
            Some(n) => n.min(MAX_OUTPUT),
            None => OUTPUT,
        };
        if item["is_open_weight"] != true
            || !has("tools")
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
            context,
            max_output,
            input,
            output,
            maximum,
        })
    }

    pub fn reviewed(&self) -> Option<&'static Reviewed> {
        REVIEWED
            .iter()
            .find(|model| self.id == model.id && self.canonical == model.canonical)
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

    pub fn reviewed(&self) -> impl Iterator<Item = &Offer> {
        REVIEWED.iter().filter_map(|model| {
            self.get(model.id)
                .filter(|offer| offer.canonical == model.canonical)
        })
    }

    pub fn review(&self, model: &str) -> Review {
        if self.get(model).is_some_and(|o| o.reviewed().is_some()) {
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
    /// larger context or output window must not expand past the launch offer.
    pub fn within_selection(mut self, selected: &Self) -> Self {
        self.0.retain(|id, current| {
            selected.get(id).is_some_and(|approved| {
                current.canonical == approved.canonical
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
    json!({"id":id,"canonical_slug":REVIEWED.iter().find(|m| m.id == id).map(|m| m.canonical.to_owned()).unwrap_or_else(||format!("{id}-1")), "context_length":131072,"is_open_weight":true,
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
    fn reserve_peak_rates_across_schedule_changes() {
        let item = scheduled();
        let catalog = Catalog::parse(&json!({"data":[item]})).unwrap();
        let offer = catalog.get(DEEPSEEK).unwrap();
        assert_eq!(offer.provider()["max_price"]["prompt"], "0.300");
        assert_eq!(offer.provider()["max_price"]["completion"], "1.200");
        assert_eq!(offer.maximum.precise(), "$0.319488000");
        assert!(
            catalog
                .affordable(DEEPSEEK, Usd::budget("0.31").unwrap())
                .is_none()
        );
        assert_eq!(catalog.affordable(DEEPSEEK, offer.maximum), Some(offer));
        let mut changed = item;
        changed["pricing"]["overrides"][0]["completion"] = json!("0.000001201");
        let refreshed = Catalog::parse(&json!({"data":[changed]})).unwrap();
        assert!(refreshed.within_selection(&catalog).get(DEEPSEEK).is_none());
    }

    #[test]
    fn only_a_reviewed_release_edits_by_approval() {
        let mut kimi = fixture(KIMI, "2e-7");
        kimi["canonical_slug"] = json!("moonshotai/kimi-k3.1-pro-next");
        let catalog = Catalog::parse(
            &json!({"data":[fixture(MISTRAL,"1e-7"), kimi, fixture("new/alias","0")]}),
        )
        .unwrap();
        let ids: Vec<_> = catalog.reviewed().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, [MISTRAL]);
        assert_eq!(catalog.review(MISTRAL), Review::Supervised);
        for id in [KIMI, "new/alias", "missing/model"] {
            assert_eq!(catalog.review(id), Review::ReadOnly);
        }
        let offer = catalog.get(MISTRAL).unwrap();
        assert_eq!(offer.provider()["max_price"]["prompt"], "0.100");
        assert_eq!(offer.context, 131_072);
        assert_eq!(offer.max_output, OUTPUT);
        assert_eq!(offer.maximum.precise(), "$0.017203200");
        assert!(offer.recognizes(&offer.canonical));
        assert!(!offer.recognizes("fake/auto"));

        let mut large = fixture(KIMI, "0.0000003");
        large["context_length"] = json!(1_048_576);
        large["pricing"]["completion"] = json!("0.000008");
        large["top_provider"] = json!({"max_completion_tokens": 943_718});
        let large_offer = Offer::parse(&large).unwrap();
        assert_eq!(large_offer.context, 1_048_576);
        assert_eq!(large_offer.max_output, MAX_OUTPUT);
        assert_eq!(large_offer.maximum.precise(), "$0.445644800");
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
            assert!(current.affordable(DEEPSEEK, Usd::MAX).is_none());
            assert!(
                current.affordable(KIMI, Usd::MAX).unwrap().input
                    < approved.get(KIMI).unwrap().input
            );
        }
    }

    #[test]
    fn refresh_rejects_context_or_output_expansion_even_without_hold_increase() {
        let mut free = fixture("lab/model:free", "0");
        free["pricing"]["completion"] = json!("0");
        let paid = fixture(DEEPSEEK, "2e-7");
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
