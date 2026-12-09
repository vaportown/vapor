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

/// Today's approvals settings file, as its fields are written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodayApprovals {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub judges: Option<Vec<TodayJudge>>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// One judge in today's approvals settings file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// A fractional setting as the stored integer in hundredths: the value times 100,
/// rounded to the nearest integer with halves away from zero. The note says what a
/// value with more than two decimals became. `None` for a value that is not finite.
#[must_use]
pub fn to_hundredths(value: f64) -> Option<(i64, Option<String>)> {
    let scaled = value * 100.0;
    if !scaled.is_finite() || scaled.abs() > (1u64 << 53) as f64 {
        return None;
    }
    let rounded = scaled.round();
    // Compare against the decimal text so 0.07 * 100 is not taken for 7.000000000000001.
    let exact = format!("{value}")
        .split_once('.')
        .is_none_or(|(_, decimals)| decimals.len() <= 2);
    let note = (!exact).then(|| format!("{value} is stored as {rounded} hundredths"));
    Some((rounded as i64, note))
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
        if let Some(panes) = routing.max_panes_per_window {
            let kept = panes.clamp(1, 64);
            if kept != panes {
                note(
                    "routing",
                    "max_panes_per_window",
                    format!("{panes} is above the limit of 64 and is stored as {kept}"),
                );
            }
            placement.insert("max_panes_per_window".into(), json!(kept));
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
                let ids: Vec<String> = judges
                    .iter()
                    .map(|j| format!("{}/{}", j.provider.as_str(), j.model))
                    .collect();
                judge.insert("harnesses".into(), json!(ids));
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
