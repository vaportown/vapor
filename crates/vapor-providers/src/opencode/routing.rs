// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only the connection and mode a person selected can supply a turn. A route
//! selects a model. It confers no authority to accept a tool or continue a run.

use super::allowance::Usd;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use vapor_core::mission_routing::classify;
use vapor_proto::missions::WorkClass;

pub const CONTEXT: u64 = 65_536;
pub const OUTPUT: u64 = 4_096;
pub const AUTO: &str = "vapor/auto";

// Auto is a small, explicit pool. A new catalog entry, router alias, or price
// change cannot silently opt another model in. A person can pin another ID.
#[derive(Clone, Copy)]
struct Revision {
    id: &'static str,
    slug: &'static str,
}

// OpenRouter can keep a listing ID while its canonical model changes.
// A new slug remains available for supervised read-only selection.
const CODER_NEXT: Revision = Revision {
    id: "qwen/qwen3-coder-next",
    slug: "qwen/qwen3-coder-next-2025-02-03",
};
const FLASH: Revision = Revision {
    id: "deepseek/deepseek-v4-flash",
    slug: "deepseek/deepseek-v4-flash-20260423",
};
const OSS: Revision = Revision {
    id: "openai/gpt-oss-120b",
    slug: "openai/gpt-oss-120b",
};
const PRO: Revision = Revision {
    id: "deepseek/deepseek-v4-pro",
    slug: "deepseek/deepseek-v4-pro-20260423",
};
const CODER: Revision = Revision {
    id: "qwen/qwen3-coder",
    slug: "qwen/qwen3-coder-480b-a35b-07-25",
};
const GLM: Revision = Revision {
    id: "z-ai/glm-5",
    slug: "z-ai/glm-5-20260211",
};

const ROUTINE: &[Revision] = &[CODER_NEXT, FLASH, OSS];
const COMPLEX: &[Revision] = &[PRO, CODER, GLM];
const TASTE: &[Revision] = &[GLM, OSS, PRO];

fn auto_revision(id: &str) -> Option<&'static str> {
    [ROUTINE, COMPLEX, TASTE]
        .into_iter()
        .flatten()
        .find(|m| m.id == id)
        .map(|m| m.slug)
}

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
        let prices = &item["pricing"];
        let input = Usd::charge(&prices["prompt"])?;
        let output = Usd::charge(&prices["completion"])?;
        for (unit, price) in prices.as_object()? {
            match unit.as_str() {
                "prompt" | "completion" => (),
                "input_cache_read" if Usd::charge(price)? <= input => (),
                _ if Usd::charge(price)? == Usd::ZERO => (),
                _ => return None,
            }
        }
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

    fn automatic(&self) -> bool {
        auto_revision(&self.id) == Some(self.canonical.as_str())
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
        self.offers().filter(|o| o.automatic())
    }

    /// Only the eligible models displayed at confirmation enter the session.
    /// Dispatch can narrow this set when spending or account limits change.
    // spec[impl routing.filter.extra-billing]
    pub fn auto_pool(mut self, funds: Usd) -> Self {
        self.0
            .retain(|_, offer| offer.automatic() && offer.maximum <= funds);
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
        let order = match class {
            WorkClass::Routine => ROUTINE,
            WorkClass::Complex => COMPLEX,
            WorkClass::Taste => TASTE,
        };
        order
            .iter()
            .chain(ROUTINE)
            .filter_map(|m| self.get(m.id))
            .find(|o| o.automatic() && o.maximum <= available)
            .or_else(|| {
                self.automatic()
                    .filter(|o| o.maximum <= available)
                    .min_by_key(|o| o.maximum)
            })
    }
}

#[cfg(test)]
pub(crate) fn fixture(id: &str, price: &str) -> Value {
    json!({"id":id,"canonical_slug":auto_revision(id).map(str::to_string).unwrap_or_else(||format!("{id}-1")), "context_length":131072,"is_open_weight":true,
        "supported_parameters":["tools","max_tokens"], "pricing":{"prompt":price,"completion":"0.000001"},
        "architecture":{"input_modalities":["text"],"output_modalities":["text"]}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn refresh_preserves_revision_unit_prices_and_the_confirmed_hold_ceiling() {
        let approved = Catalog::parse(&json!({"data":[
            fixture(PRO.id,"2e-7"),fixture(OSS.id,"2e-7"),fixture(GLM.id,"2e-7"),
            fixture(CODER.id,"2e-7"), fixture(CODER_NEXT.id,"1e-7")
        ]}))
        .unwrap();
        let mut changed = fixture(GLM.id, "1e-7");
        changed["canonical_slug"] = json!("z-ai/new-revision");
        let mut dearer_output = fixture(CODER.id, "1e-7");
        dearer_output["pricing"]["completion"] = json!("0.000002");
        let mut longer_context = fixture(CODER_NEXT.id, "1e-7");
        longer_context["context_length"] = json!(262144);
        let current = Catalog::parse(&json!({"data":[
            fixture(PRO.id,"3e-7"),fixture(OSS.id,"1e-7"),changed,dearer_output,
            fixture(FLASH.id,"1e-7"),longer_context
        ]}))
        .unwrap()
        .within_selection(&approved);
        assert_eq!(current.offers().count(), 1);
        assert!(current.choose(Some(PRO.id), "test", Usd::MAX).is_none());
        let offer = current
            .choose(None, "investigate concurrency", Usd::MAX)
            .unwrap();
        assert_eq!(offer.id, OSS.id);
        assert!(offer.input < approved.get(OSS.id).unwrap().input);
    }

    #[test]
    fn preview_and_routing_share_the_eligible_subset() {
        let catalog = Catalog::parse(
            &json!({"data":[fixture(COMPLEX[0].id,"2e-7"),fixture(TASTE[0].id,"1e-7")]}),
        )
        .unwrap();
        let funds = Usd::budget("1").unwrap();
        for (class, text, id) in [
            (WorkClass::Routine, "fix spelling", TASTE[0].id),
            (WorkClass::Complex, "investigate concurrency", COMPLEX[0].id),
            (WorkClass::Taste, "write release notes", TASTE[0].id),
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
            &json!({"data":[fixture(ROUTINE[0].id,"1e-7"),fixture(COMPLEX[0].id,"1e-6"),
              fixture(TASTE[0].id,"2e-7"),fixture("small/experimental","0")]}),
        )
        .unwrap();
        let full = Usd::budget("1").unwrap();
        for (text, id) in [
            ("fix spelling", ROUTINE[0].id),
            ("investigate concurrency", COMPLEX[0].id),
            ("write release notes", TASTE[0].id),
        ] {
            assert_eq!(c.choose(None, text, full).unwrap().id, id);
        }
        let remaining = Usd::budget("0.02").unwrap();
        assert_eq!(
            c.choose(None, "diagnose", remaining).unwrap().id,
            ROUTINE[0].id
        );
        assert!(
            c.choose(Some(COMPLEX[0].id), "diagnose", remaining)
                .is_none()
        );
        assert_eq!(c.automatic().count(), 3);
        assert_eq!(c.offers().count(), 4);
        let o = c.get(ROUTINE[0].id).unwrap();
        assert_eq!(o.provider()["max_price"]["prompt"], "0.100");
        assert_eq!(o.maximum.precise(), "$0.017203200");
        assert!(o.recognizes(&o.canonical));
        assert!(!o.recognizes("fake/auto"));
    }

    #[test]
    fn a_top_up_cannot_add_a_model_to_a_running_session() {
        let catalog =
            Catalog::parse(&json!({"data":[fixture(CODER_NEXT.id,"1e-7"),fixture(PRO.id,"1e-6")]}))
                .unwrap();
        let launch = catalog.auto_pool(Usd::budget("0.02").unwrap());
        assert!(launch.get(PRO.id).is_none());
        assert_eq!(
            launch
                .choose(None, "investigate concurrency", Usd::MAX)
                .unwrap()
                .id,
            CODER_NEXT.id
        );
        assert!(launch.choose(None, "fix spelling", Usd::ZERO).is_none());
    }

    #[test]
    fn an_alias_that_changes_revision_requires_a_manual_choice() {
        let id = "qwen/qwen3-coder-next";
        let mut item = fixture(id, "1e-7");
        item["canonical_slug"] = json!("qwen/qwen3-coder-next-unknown");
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
        fn model_identifiers_are_two_terminal_safe_segments(s in ".{0,170}") {
            if valid_model(&s) {
                prop_assert_eq!(s.split('/').count(),2);
                prop_assert!(s.is_ascii() && !s.trim_end_matches(":free").contains(['\n','\r',' ',':','\\','?','#','&','%']));
            }
        }
    }
}
