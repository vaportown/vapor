// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Trail owns rates and quotes. A model name alone can never authorize a call.
use super::revisions::pipe;
use serde_json::{Value, json};
use std::path::Path;
use tokio::process::Command;
use vapor_providers::digest::Usage;

#[derive(Debug, PartialEq)]
pub(crate) enum Receipt {
    Priced { microfuel: u64, basis: String },
    Unpriced,
    NoUsage,
}

impl Receipt {
    fn decode(value: Value) -> Option<Self> {
        match value.get("microfuel")? {
            Value::Null => match value["reason"].as_str()? {
                "unpriced_call" => Some(Self::Unpriced),
                "no_usage" => Some(Self::NoUsage),
                _ => None,
            },
            amount if value.get("reason").is_none() => {
                let basis = value["basis"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)?;
                Some(Self::Priced {
                    microfuel: amount.as_u64()?,
                    basis: basis.to_owned(),
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Counts {
    input: u64,
    cache_read: u64,
    cache_write: u64,
    hour: Option<u64>,
    output: u64,
}

impl Counts {
    pub(crate) fn split(
        [input, cache_read, short, hour, output]: vapor_store::used::Tokens,
    ) -> Option<Self> {
        Some(Self {
            input,
            cache_read,
            cache_write: short.checked_add(hour)?,
            hour: (hour > 0).then_some(hour),
            output,
        })
    }

    pub(crate) fn total(usage: &Usage) -> Option<Self> {
        let hour = usage
            .cache_creation
            .as_ref()
            .map(|c| c.ephemeral_1h_input_tokens);
        if hour.is_some_and(|n| n > usage.cache_creation_input_tokens) {
            return None;
        }
        Some(Self {
            input: usage.input_tokens,
            cache_read: usage.cache_read_input_tokens,
            cache_write: usage.cache_creation_input_tokens,
            hour,
            output: usage.output_tokens,
        })
    }

    fn report(self, provider: &str, model: &str) -> Value {
        json!({
            "provider":provider,"model":model,"input":self.input,"output":self.output,
            "cache_read":self.cache_read,"cache_write":self.cache_write,"cache_write_1h":self.hour,
        })
    }

    pub(crate) async fn quote(self, path: &Path, provider: &str, model: &str) -> Option<Receipt> {
        if !vapor_providers::trail::accepts_usage(provider) {
            return Some(Receipt::Unpriced);
        }
        let body = serde_json::to_vec(&self.report(provider, model)).ok()?;
        let mut cmd = Command::new(path);
        cmd.arg("helper-receipt");
        let bytes = pipe(cmd, Some(&body), 65_536).await?;
        Receipt::decode(serde_json::from_slice(&bytes).ok()?)
    }
}

pub(crate) struct Probe<'a> {
    pub(crate) provider: &'a str,
    pub(crate) model: &'a str,
    pub(crate) tokens: vapor_store::used::Tokens,
}

/// Trail accepts up to 192 reports per process. A model can need
/// five rates and one check of its largest context.
pub(crate) const MODELS: usize = 192 / 6;

/// [missions.fuel] [sessions.live] Every probe has nonzero usage.
/// Validate the whole reply before the caller remembers any price.
pub(crate) async fn rates(path: &Path, probes: &[Probe<'_>]) -> Option<Vec<Option<u64>>> {
    let mut reports = Vec::new();
    for probe in probes {
        if vapor_providers::trail::accepts_usage(probe.provider) {
            reports.push(Counts::split(probe.tokens)?.report(probe.provider, probe.model));
        }
    }
    if reports.is_empty() {
        return Some(vec![None; probes.len()]);
    }
    let body = serde_json::to_vec(&reports).ok()?;
    if body.len() > 65_536 || reports.len() > 192 {
        return None;
    }
    let mut cmd = Command::new(path);
    cmd.args(["helper-receipt", "--batch"]);
    let bytes = pipe(cmd, Some(&body), 65_536).await?;
    decode_rates(&bytes, probes)
}

fn decode_rates(bytes: &[u8], probes: &[Probe<'_>]) -> Option<Vec<Option<u64>>> {
    let mut rows = serde_json::from_slice::<Vec<Value>>(bytes)
        .ok()?
        .into_iter();
    let mut rates = Vec::with_capacity(probes.len());
    for probe in probes {
        if !vapor_providers::trail::accepts_usage(probe.provider) {
            rates.push(None);
            continue;
        }
        rates.push(match Receipt::decode(rows.next()?)? {
            Receipt::Priced { microfuel, .. } => Some(microfuel),
            Receipt::Unpriced => None,
            Receipt::NoUsage => return None,
        });
    }
    rows.next().is_none().then_some(rates)
}

/// Names are candidates only. Ask for a receipt before selecting a price.
pub(crate) async fn price_references(path: &Path, provider: &str) -> Option<Vec<String>> {
    let mut cmd = Command::new(path);
    cmd.args(["price-references", "--provider", provider]);
    let bytes = pipe(cmd, None, 4 * 1024 * 1024).await?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // [missions.fuel] [sessions.live] A partial response must never
    // shift a price onto another model or token class.
    #[tokio::test]
    async fn rate_probes_use_one_ordered_batch_or_discard_the_whole_reply() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        let probes = [
            Probe {
                provider: "openai",
                model: "first",
                tokens: [100_000, 0, 0, 0, 0],
            },
            Probe {
                provider: "grok",
                model: "other",
                tokens: [100_000, 0, 0, 0, 0],
            },
            Probe {
                provider: "google",
                model: "second",
                tokens: [0, 0, 0, 0, 100_000],
            },
            Probe {
                provider: "xai",
                model: "grok-4.7",
                tokens: [0, 100_000, 0, 0, 0],
            },
            Probe {
                provider: "anthropic",
                model: "last",
                tokens: [0, 0, 0, 100_000, 0],
            },
        ];
        let price = json!({"microfuel":12,"basis":"base"});
        let missing = json!({"microfuel":null,"reason":"unpriced_call"});
        let last = json!({"microfuel":34,"basis":"local"});
        let cached = json!({"microfuel":23,"basis":"base"});
        let reply = json!([price, missing, cached, last]);
        vapor_test_support::write_executable(
            &bin,
            format!(
                r#"#!/bin/sh
test "$*" = "helper-receipt --batch" || exit 1
cat > "$0.input"
echo '{reply}'
"#
            ),
            0o700,
        );
        assert_eq!(
            rates(&bin, &probes).await,
            Some(vec![Some(12), None, None, Some(23), Some(34)])
        );
        let body = std::fs::read(bin.with_extension("input")).unwrap();
        let sent: Vec<Value> = serde_json::from_slice(&body).unwrap();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[0]["model"], "first");
        assert_eq!(sent[1]["model"], "second");
        assert_eq!(sent[2]["provider"], "xai");
        assert_eq!(sent[2]["model"], "grok-4.7");
        assert_eq!(sent[2]["cache_read"], 100_000);
        assert_eq!(sent[3]["model"], "last");
        assert_eq!(sent[3]["cache_write"], 100_000);
        assert_eq!(sent[3]["cache_write_1h"], 100_000);
        for broken in [
            json!([price, missing, last]),
            json!([price, missing, cached, last, last]),
            json!([price, missing, {"microfuel":42}, last]),
            json!([price, {"microfuel":null,"reason":"no_usage"}, cached, last]),
        ] {
            assert!(decode_rates(broken.to_string().as_bytes(), &probes).is_none());
        }
    }

    #[test]
    fn one_hour_writes_are_a_subset_of_the_total() {
        let mut usage = Usage {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_input_tokens: 3,
            cache_creation_input_tokens: 300,
            cache_creation: Some(vapor_providers::digest::CacheCreation {
                ephemeral_5m_input_tokens: 200,
                ephemeral_1h_input_tokens: 100,
            }),
        };
        assert_eq!(
            Counts::split([1, 3, 200, 100, 2]).unwrap(),
            Counts::total(&usage).unwrap()
        );
        usage.cache_creation_input_tokens = 99;
        assert!(Counts::total(&usage).is_none());
        assert!(Counts::split([1, 0, u64::MAX, 1, 0]).is_none());
    }
    #[test]
    fn missing_usage_and_an_unpriced_call_are_distinct_from_a_broken_receipt() {
        for (reason, expected) in [
            ("no_usage", Receipt::NoUsage),
            ("unpriced_call", Receipt::Unpriced),
        ] {
            assert_eq!(
                Receipt::decode(json!({"microfuel": null,"reason":reason})),
                Some(expected)
            );
        }
        for bad in [
            json!({}),
            json!({"microfuel":null}),
            json!({"microfuel":0,"basis":""}),
            json!({"microfuel":0,"basis":"x","reason":"unpriced_call"}),
            json!({"microfuel":-1,"basis":"x"}),
        ] {
            assert_eq!(Receipt::decode(bad), None);
        }
    }

    #[test]
    fn receipt_preserves_the_complete_rate_identifier() {
        let bundle = "models.dev/2026-12-13/standard-text-v1";
        let overlay = format!("{bundle}+sha256:{}", "a".repeat(64));
        for basis in [bundle.to_owned(), overlay, "x".repeat(128)] {
            assert_eq!(
                Receipt::decode(json!({"microfuel": 1, "basis": basis})),
                Some(Receipt::Priced {
                    microfuel: 1,
                    basis
                })
            );
        }
        assert_eq!(
            Receipt::decode(json!({"microfuel":1,"basis":"x".repeat(129)})),
            None
        );
    }

    #[tokio::test]
    async fn broken_catalog_output_cannot_fall_back_to_other_rates() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("trail");
        vapor_test_support::write_executable(
            &bin,
            r#"#!/bin/sh
test "$1 $2 $3" = "price-references --provider openai" || exit 1
echo '["one","two"]'
"#,
            0o700,
        );
        assert_eq!(
            price_references(&bin, "openai").await.unwrap(),
            ["one", "two"]
        );
        assert!(price_references(&bin, "google").await.is_none());
    }
}
