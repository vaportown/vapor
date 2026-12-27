// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Trail owns rates and quotes. A model name alone can never authorize a call.
use super::revisions::pipe;
use serde_json::{Value, json};
use std::{
    io::{BufReader, Read},
    path::{Path, PathBuf},
};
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

    pub(crate) async fn quote(self, path: &Path, provider: &str, model: &str) -> Option<Receipt> {
        let body = serde_json::to_vec(&json!({
            "provider":provider,"model":model,"input":self.input,"output":self.output,
            "cache_read":self.cache_read,"cache_write":self.cache_write,"cache_write_1h":self.hour,
        }))
        .ok()?;
        let mut cmd = Command::new(path);
        cmd.arg("helper-receipt");
        let bytes = pipe(cmd, Some(&body), 65_536).await?;
        Receipt::decode(serde_json::from_slice(&bytes).ok()?)
    }
}

pub(crate) enum Catalog<'a> {
    Legacy(Option<PathBuf>),
    Trail(&'a Path),
}

impl<'a> Catalog<'a> {
    pub(crate) fn for_binary(bin: &'a Path) -> Self {
        let name = bin
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if matches!(
            name.strip_suffix(".exe").unwrap_or(name),
            "vapor-trail-0.6.17" | "vapor-trail-0.6.18"
        ) {
            Self::Legacy(cache_path())
        } else {
            Self::Trail(bin)
        }
    }

    pub(crate) async fn models(self, provider: &'static str) -> Option<Vec<String>> {
        match self {
            Self::Legacy(cache) => crate::blocking::run(move || legacy_models(cache, provider))
                .await
                .ok(),
            Self::Trail(path) => {
                let mut cmd = Command::new(path);
                cmd.args(["price-references", "--provider", provider]);
                let bytes = pipe(cmd, None, 4 * 1024 * 1024).await?;
                serde_json::from_slice(&bytes).ok()
            }
        }
    }
}

// Trail 0.6.17 and 0.6.18 expose individual forecasts but no catalog command. These are
// the summary releases in their shared data/rates.json. Only Trail supplies the rates.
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
fn cache_path() -> Option<PathBuf> {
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

fn legacy_models(cache: Option<PathBuf>, provider: &str) -> Vec<String> {
    let data: Option<Value> = cache.and_then(|path| {
        let file = vapor_os::private_file::open_regular(&path).ok()?;
        serde_json::from_reader(BufReader::new(file.take(4 * 1024 * 1024))).ok()
    });
    let cached = data
        .as_ref()
        .and_then(|v| v["providers"][provider].as_object())
        .into_iter()
        .flat_map(|models| models.keys().map(String::as_str));
    BUNDLED
        .iter()
        .copied()
        .chain(cached)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn releases_without_the_catalog_command_use_the_cache_adapter() {
        for suffix in ["", ".exe"] {
            for (version, legacy) in [("0.6.17", true), ("0.6.18", true), ("0.6.19", false)] {
                let name = format!("vapor-trail-{version}{suffix}");
                assert_eq!(
                    matches!(Catalog::for_binary(Path::new(&name)), Catalog::Legacy(_)),
                    legacy
                );
            }
        }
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
            Catalog::for_binary(&bin).models("openai").await.unwrap(),
            ["one", "two"]
        );
        assert!(Catalog::for_binary(&bin).models("google").await.is_none());
    }
}
