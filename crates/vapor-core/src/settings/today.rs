// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Today's configuration as a global settings document.
//!
//! Callers parse today's files and pass the values in; nothing here reads a file or the
//! environment. With only this document as the global layer, [`super::resolve`] gives the
//! placement, model order, and approvals settings that today's readers give.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use vapor_proto::ProviderKind;

use crate::RoutingConfig;
use crate::mission_routing::MissionRoutingPreferences;

/// Today's approvals settings file, as its fields are written. It reads exactly the
/// texts today's reader reads: a test in the CLI compares the two.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodayApprovals {
    pub mode: Option<String>,
    pub judges: Option<Vec<TodayJudge>>,
    #[serde(default)]
    pub elevated_judges: Option<Vec<TodayJudge>>,
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub fast_allow: Option<bool>,
    #[serde(default)]
    pub local_ml: Option<bool>,
    #[serde(default)]
    pub auto_followup: Option<bool>,
    #[serde(default)]
    pub max_auto_followups: Option<u8>,
}

/// One judge in today's approvals settings file. Unknown fields are refused, as
/// today's reader refuses them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodayJudge {
    pub provider: ProviderKind,
    pub model: String,
}

/// Today's configuration, already parsed.
#[derive(Debug, Clone, Copy, Default)]
pub struct TodayConfig<'a> {
    /// The placement rules file, if there is one.
    pub routing: Option<&'a RoutingConfig>,
    /// The mission routing preferences file, if there is one.
    pub mission_routing: Option<&'a MissionRoutingPreferences>,
    /// The approvals settings file: `None` when there is none, an error when it exists
    /// but could not be read or understood. The environment override is per process and
    /// is not seeded.
    pub approvals: Option<Result<&'a TodayApprovals, &'a str>>,
}

/// Something the seeding changed or could not carry, for the seeding summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedNote {
    pub source: String,
    pub field: String,
    pub message: String,
}

/// The global settings document seeded from today's configuration, with notes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seeded {
    pub settings: Value,
    pub notes: Vec<SeedNote>,
}

/// A fractional setting as the stored integer in hundredths, from the number's decimal
/// text: the value times 100, rounded to the nearest integer with halves away from zero,
/// computed on the digits so no binary fraction can move a half. The note says what a
/// value with more than two decimals became. `None` for text that is not a decimal
/// number or whose result is beyond 2^53.
#[must_use]
pub fn hundredths_from_text(text: &str) -> Option<(i64, Option<String>)> {
    let t = text.trim();
    let (negative, unsigned) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => (&unsigned[..i], unsigned[i + 1..].parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || !(-400..=400).contains(&exponent)
    {
        return None;
    }
    let digits: Vec<u8> = whole
        .bytes()
        .chain(fraction.bytes())
        .map(|b| b - b'0')
        .collect();
    // Where the point falls in `digits` once the value is multiplied by 100.
    let point = whole.len() as i64 + i64::from(exponent) + 2;
    let mut magnitude: i128 = 0;
    for (i, d) in digits.iter().enumerate() {
        if (i as i64) < point {
            magnitude = magnitude.checked_mul(10)?.checked_add(i128::from(*d))?;
            if magnitude > 1 << 54 {
                return None;
            }
        }
    }
    // Digits the point falls short of are zeros.
    for _ in digits.len() as i64..point.max(0) {
        magnitude = magnitude.checked_mul(10)?;
        if magnitude > 1 << 54 {
            return None;
        }
    }
    let dropped: &[u8] = if point < 0 {
        &digits
    } else {
        digits.get(point as usize..).unwrap_or(&[])
    };
    let first_dropped = if point < 0 {
        0
    } else {
        dropped.first().copied().unwrap_or(0)
    };
    if first_dropped >= 5 {
        magnitude += 1;
    }
    if magnitude > 1 << 53 {
        return None;
    }
    let result = if negative { -magnitude } else { magnitude } as i64;
    let note = dropped
        .iter()
        .any(|d| *d != 0)
        .then(|| format!("{t} is stored as {result} hundredths"));
    Some((result, note))
}

/// [`hundredths_from_text`] for a number already parsed, through its shortest decimal
/// text. `None` for a value that is not finite.
#[must_use]
pub fn to_hundredths(value: f64) -> Option<(i64, Option<String>)> {
    if !value.is_finite() {
        return None;
    }
    hundredths_from_text(&format!("{value}"))
}

/// Maps today's configuration to a global settings document.
#[must_use]
pub fn from_today(today: &TodayConfig<'_>) -> Seeded {
    let mut settings = Map::new();
    let mut notes = Vec::new();
    let mut note = |source: &str, field: &str, message: String| {
        notes.push(SeedNote {
            source: source.into(),
            field: field.into(),
            message,
        });
    };

    let mut placement = Map::new();
    if let Some(routing) = today.routing {
        if !routing.buckets.is_empty() {
            placement.insert("buckets".into(), json!(routing.buckets));
        }
        if !routing.rules.is_empty() {
            let rules = routing.rules.iter().map(rule_value).collect();
            placement.insert("rules".into(), Value::Array(rules));
        }
        match routing.max_panes_per_window {
            Some(0) => note(
                "routing",
                "max_panes_per_window",
                "0 is not a pane count: a window holds at least 1 pane, so it is not seeded".into(),
            ),
            Some(panes) => {
                placement.insert("max_panes_per_window".into(), json!(panes));
            }
            None => {}
        }
        if let Some(provider) = routing.default_provider {
            placement.insert("default_provider".into(), json!(provider.as_str()));
        }
    }
    if !placement.is_empty() {
        settings.insert("placement".into(), Value::Object(placement));
    }

    if let Some(prefs) = today.mission_routing {
        settings.insert(
            "route".into(),
            json!({"class_orders": {"taste": prefs.taste, "complex": prefs.complex, "routine": prefs.routine}}),
        );
    }

    let mut approvals = Map::new();
    match today.approvals {
        None => {}
        Some(Err(why)) => {
            note(
                "approvals",
                "mode",
                format!(
                    "the file could not be used ({why}); stored as off, as today's reader does"
                ),
            );
            approvals.insert("mode".into(), json!("off"));
        }
        Some(Ok(file)) => {
            if let Some(word) = &file.mode {
                let mode = approvals_mode(word).unwrap_or_else(|| {
                    note(
                        "approvals",
                        "mode",
                        format!("unknown mode {word:?}; stored as off, as today's reader does"),
                    );
                    "off"
                });
                approvals.insert("mode".into(), json!(mode));
            }
            let mut judge = Map::new();
            if let Some(judges) = &file.judges {
                judge.insert("judges".into(), json!(judges));
            }
            if let Some(secs) = file.timeout_secs {
                let kept = secs.clamp(5, 600);
                if kept != secs {
                    note(
                        "approvals",
                        "timeout_secs",
                        format!(
                            "{secs} is outside 5 to 600 and is stored as {kept}, as today's reader uses it"
                        ),
                    );
                }
                judge.insert("timeout_secs".into(), json!(kept));
            }
            if !judge.is_empty() {
                approvals.insert("judge".into(), Value::Object(judge));
            }
            if file.elevated_judges.is_some() {
                note(
                    "approvals",
                    "elevated_judges",
                    "elevated_judges is read directly from approvals.json and is not seeded into the global settings layer".into(),
                );
            }
            if file.fast_allow.is_some() {
                note(
                    "approvals",
                    "fast_allow",
                    "fast_allow is read directly from approvals.json and is not seeded into the global settings layer".into(),
                );
            }
            if file.local_ml.is_some() {
                note(
                    "approvals",
                    "local_ml",
                    "local_ml is read directly from approvals.json and is not seeded into the global settings layer".into(),
                );
            }
            if file.auto_followup.is_some() {
                note(
                    "approvals",
                    "auto_followup",
                    "auto_followup is read directly from approvals.json and is not seeded into the global settings layer".into(),
                );
            }
            if file.max_auto_followups.is_some() {
                note(
                    "approvals",
                    "max_auto_followups",
                    "max_auto_followups is read directly from approvals.json and is not seeded into the global settings layer".into(),
                );
            }
        }
    }
    if !approvals.is_empty() {
        settings.insert("approvals".into(), Value::Object(approvals));
    }

    Seeded {
        settings: Value::Object(settings),
        notes,
    }
}

/// Today's approvals mode words and their aliases.
fn approvals_mode(word: &str) -> Option<&'static str> {
    match word.trim().to_ascii_lowercase().as_str() {
        "auto" | "on" => Some("auto"),
        "review" | "log" | "log-only" => Some("review"),
        "off" | "ask" | "none" => Some("off"),
        _ => None,
    }
}

/// A placement rule without its unset fields.
fn rule_value(rule: &crate::RoutingRule) -> Value {
    let mut value = serde_json::to_value(rule).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.retain(|_, v| !(v.is_null() || v.as_array().is_some_and(Vec::is_empty)));
    }
    value
}
