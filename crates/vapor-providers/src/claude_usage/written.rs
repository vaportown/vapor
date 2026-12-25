// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What Claude Code wrote down about its own limits.
//!
//! `/usage` leaves its whole answer in the client's settings, with the account it is for.
//! Reading that costs nothing, while the client itself can take many seconds to answer on a
//! busy machine.
//!
//! The file isn't documented. When something in it is missing or odd there is no reading, and
//! the caller asks the client. Sessions also write `usage-gauge.json`, more often but without
//! an account. After another sign-in, that can be about the wrong one.

use super::{ClaudeUsageReport, RESET_WINDOW_SLACK_SECS, SummaryWindows, reset_offered};
use crate::antigravity::{FIVE_HOUR_WINDOW_SECS, WEEKLY_WINDOW_SECS, parse_rfc3339_to_unix_secs};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;
use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

/// A reading counts for this long. Then the client is asked again.
const RECENT: u64 = 5 * 60;
/// The settings also hold the history of every project.
const LARGEST: u64 = 64 * 1024 * 1024;

/// Claude Code's own reading of a login's limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    email: String,
    org_id: String,
    pub report: ClaudeUsageReport,
}

impl Written {
    /// Whether the reading is for the account that `claude auth status` names.
    pub fn is_for(&self, status: &Value) -> bool {
        status["orgId"] == self.org_id
            && status["email"]
                .as_str()
                .is_some_and(|email| email.eq_ignore_ascii_case(&self.email))
    }
}

/// The reading in the file `settings`. `None` when only the client can say.
pub fn written(settings: &Path, now_secs: u64) -> Option<Written> {
    reading(read_json(settings)?, now_secs)
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let file = fs::metadata(path).ok()?;
    if !file.is_file() || file.len() > LARGEST {
        return None;
    }
    serde_json::from_reader(BufReader::new(File::open(path).ok()?.take(LARGEST))).ok()
}

#[derive(Deserialize)]
struct Settings {
    #[serde(rename = "oauthAccount")]
    account: Account,
    #[serde(rename = "cachedUsageUtilization")]
    answer: Answer,
    #[serde(default, rename = "cachedGrowthBookFeatures")]
    features: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    account_uuid: String,
    organization_uuid: String,
    email_address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    fetched_at_ms: u64,
    account_uuid: String,
    utilization: Limits,
}

// A limit that a plan doesn't have is `null`. Without its name, the file has another shape.
#[derive(Deserialize)]
struct Limits {
    #[serde(deserialize_with = "Option::deserialize")]
    five_hour: Option<Limit>,
    #[serde(deserialize_with = "Option::deserialize")]
    seven_day: Option<Limit>,
    limits: Vec<ScopedLimit>,
}

#[derive(Deserialize)]
struct Limit {
    #[serde(rename = "utilization_precise", alias = "percent_precise")]
    used: f64,
    #[serde(deserialize_with = "Option::deserialize")]
    resets_at: Option<String>,
}

#[derive(Deserialize)]
struct ScopedLimit {
    kind: String,
    #[serde(deserialize_with = "Option::deserialize")]
    scope: Option<Scope>,
    #[serde(flatten)]
    limit: Limit,
}

#[derive(Deserialize)]
struct Scope {
    model: Option<Model>,
    surface: Option<Value>,
}

#[derive(Deserialize)]
struct Model {
    display_name: Option<String>,
}

fn reading(settings: Settings, now: u64) -> Option<Written> {
    let Settings {
        account,
        answer,
        features,
    } = settings;
    let read = answer.fetched_at_ms / 1_000;
    // The account changes at once when another one signs in, and the answer stays. A file can
    // also be written after the caller looked at the clock.
    if answer.account_uuid != account.account_uuid
        || !(now.saturating_sub(RECENT)..=now.saturating_add(RECENT)).contains(&read)
    {
        return None;
    }
    let limits = answer.utilization;
    let usage = UsageSnapshot {
        observed_at_secs: read.min(now),
        five_hour: match limits.five_hour {
            Some(limit) => Some(limit.window(FIVE_HOUR_WINDOW_SECS, now)?),
            None => None,
        },
        weekly: match limits.seven_day {
            Some(limit) => Some(limit.window(WEEKLY_WINDOW_SECS, now)?),
            None => None,
        },
        groups: models(limits.limits, now)?,
        earned_reset_available: false,
    };
    if usage.five_hour.is_none() && usage.weekly.is_none() {
        return None;
    }
    let fable = usage.groups.iter().find(|group| group.name == "fable");
    Some(Written {
        email: account.email_address,
        org_id: account.organization_uuid,
        report: ClaudeUsageReport {
            fable_weekly: fable.and_then(|group| group.weekly.clone()),
            five_hour_limit_reset_offered: Some(reset_offered(&features)),
            summary_windows: summary_windows(&usage),
            reset_meter_verified: false,
            snapshot: usage,
        },
    })
}

/// What is used, or `None` for a number that makes no sense. Paid use can pass 100 percent.
fn used(percent: f64) -> Option<BasisPoints> {
    let points = (percent * 100.0).round().min(10_000.0);
    // 99.996 percent still has room.
    let points = if percent < 100.0 {
        points.min(9_999.0)
    } else {
        points
    };
    (percent >= 0.0).then_some(BasisPoints(points as u16))
}

impl Limit {
    /// `None` for a limit that makes no sense.
    fn window(self, window_secs: u64, now: u64) -> Option<QuotaWindow> {
        let latest = now.saturating_add(window_secs + RESET_WINDOW_SLACK_SECS);
        let resets_at_secs = match self.resets_at {
            // After its reset, the number is about the limit before.
            Some(at) => Some(
                parse_rfc3339_to_unix_secs(&at)
                    .filter(|at| (now.saturating_add(1)..=latest).contains(at))?,
            ),
            // An unused limit may not have started.
            None if self.used == 0.0 => None,
            None => return None,
        };
        Some(QuotaWindow {
            used: used(self.used)?,
            resets_at_secs,
            window_secs,
        })
    }
}

fn models(limits: Vec<ScopedLimit>, now: u64) -> Option<Vec<QuotaGroup>> {
    let mut groups = BTreeMap::new();
    for ScopedLimit { kind, scope, limit } in limits {
        // A limit on a surface, such as Cowork, doesn't stop Claude Code.
        let model = scope
            .filter(|scope| kind == "weekly_scoped" && scope.surface.is_none())
            .and_then(|scope| scope.model?.display_name)
            .and_then(|name| {
                ["fable", "opus", "sonnet"]
                    .into_iter()
                    .find(|known| name.eq_ignore_ascii_case(known))
            });
        if let Some(name) = model {
            groups.insert(
                name,
                QuotaGroup {
                    name: name.into(),
                    models: vec![name.into()],
                    five_hour: None,
                    weekly: Some(limit.window(WEEKLY_WINDOW_SECS, now)?),
                },
            );
        }
    }
    Some(groups.into_values().collect())
}

/// What [`super::summary_windows`] says of a printed report.
fn summary_windows(usage: &UsageSnapshot) -> Option<SummaryWindows> {
    let week = usage.weekly.as_ref()?;
    let resets = week.resets_at_secs?;
    if usage.groups.iter().any(|group| group.name != "fable") {
        return None;
    }
    if let Some(session) = &usage.five_hour {
        return session
            .resets_at_secs
            .map(|_| SummaryWindows::SessionAndWeek);
    }
    let fable = usage.groups.first()?.weekly.as_ref()?;
    (week.used < BasisPoints::FULL && fable.resets_at_secs == Some(resets))
        .then_some(SummaryWindows::WeeklyOnly(resets))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_usage::limit_reset_offered;
    use proptest::prelude::*;
    use serde_json::json;

    const NOW: u64 = 1_800_000_000;
    /// Six days after `NOW`.
    const WEEK: &str = "2027-01-21T08:00:00+00:00";
    const WEEK_SECS: u64 = 1_800_518_400;
    /// Two hours after `NOW`.
    const SESSION: &str = "2027-01-15T10:00:00+00:00";
    const SESSION_SECS: u64 = 1_800_007_200;

    fn settings() -> Value {
        json!({
            "projects": {"/work": {"history": []}},
            "oauthAccount": {
                "accountUuid": "account",
                "organizationUuid": "organization",
                "emailAddress": "You@example.com",
            },
            "cachedUsageUtilization": {
                "fetchedAtMs": (NOW - 60) * 1_000 + 957,
                "accountUuid": "account",
                "utilization": {
                    "five_hour": {"utilization": 12, "utilization_precise": 12.3, "resets_at": SESSION},
                    "seven_day": {"utilization": 5, "utilization_precise": 4.6, "resets_at": WEEK},
                    "seven_day_opus": null,
                    "limits": [
                        {"kind": "weekly_all", "percent_precise": 4.6, "resets_at": WEEK, "scope": null},
                        {"kind": "weekly_scoped", "percent_precise": 81.25, "resets_at": WEEK,
                         "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}},
                        {"kind": "weekly_scoped", "percent_precise": 50, "resets_at": WEEK,
                         "scope": {"model": null, "surface": "cowork"}},
                    ],
                },
            },
        })
    }

    fn read(settings: &Value) -> Option<Written> {
        reading(serde_json::from_value(settings.clone()).ok()?, NOW)
    }

    fn shared(written: &Written) -> (u64, u16, u16) {
        let usage = &written.report.snapshot;
        let used = |window: &Option<QuotaWindow>| window.as_ref().unwrap().used.0;
        (
            NOW - usage.observed_at_secs,
            used(&usage.five_hour),
            used(&usage.weekly),
        )
    }

    #[test]
    fn the_whole_answer_has_every_limit_and_its_account() {
        let written = read(&settings()).unwrap();
        assert_eq!(shared(&written), (60, 1_230, 460));
        let usage = &written.report.snapshot;
        let session = usage.five_hour.as_ref().unwrap();
        let week = usage.weekly.as_ref().unwrap();
        assert_eq!(session.resets_at_secs, Some(SESSION_SECS));
        assert_eq!(week.resets_at_secs, Some(WEEK_SECS));
        assert_eq!(usage.groups.len(), 1);
        assert_eq!(usage.groups[0].models, ["fable"]);
        assert_eq!(written.report.fable_weekly.as_ref().unwrap().used.0, 8_125);
        assert_eq!(
            written.report.summary_windows,
            Some(SummaryWindows::SessionAndWeek)
        );
        // Only the client's own words may prove that a reset went through.
        assert!(!written.report.reset_meter_verified);

        let mut status = json!({"email": "you@example.com", "orgId": "organization"});
        assert!(written.is_for(&status));
        status["orgId"] = json!("another");
        assert!(!written.is_for(&status));
        status = json!({"email": "else@example.com", "orgId": "organization"});
        assert!(!written.is_for(&status));
    }

    #[test]
    fn a_plan_without_a_session_limit_has_none() {
        let mut settings = settings();
        settings["cachedUsageUtilization"]["utilization"]["five_hour"] = Value::Null;
        let report = read(&settings).unwrap().report;
        assert_eq!(report.snapshot.five_hour, None);
        assert_eq!(
            report.summary_windows,
            Some(SummaryWindows::WeeklyOnly(WEEK_SECS))
        );
    }

    /// Each change must make the client answer, because the file can't.
    #[test]
    fn anything_missing_or_odd_is_no_reading() {
        let usage = "/cachedUsageUtilization/utilization";
        let ms = |secs: u64| json!(secs * 1_000);
        let cases = [
            // Another account signed in.
            ("/oauthAccount/accountUuid".into(), json!("another")),
            ("/oauthAccount".into(), Value::Null),
            // Too old, and from a clock that was ahead.
            ("/cachedUsageUtilization/fetchedAtMs".into(), ms(NOW - 301)),
            ("/cachedUsageUtilization/fetchedAtMs".into(), ms(NOW + 301)),
            ("/cachedUsageUtilization/fetchedAtMs".into(), json!("now")),
            (format!("{usage}/seven_day"), json!({"resets_at": WEEK})),
            (format!("{usage}/seven_day/utilization_precise"), json!("5")),
            (format!("{usage}/seven_day/utilization_precise"), json!(-1)),
            // Its week ended after the reading, and a week can't end in ten days.
            (
                format!("{usage}/seven_day/resets_at"),
                json!("2027-01-15T08:00:00Z"),
            ),
            (
                format!("{usage}/seven_day/resets_at"),
                json!("2027-01-25T08:00:00Z"),
            ),
            (format!("{usage}/seven_day/resets_at"), json!("Friday")),
            (format!("{usage}/seven_day/resets_at"), Value::Null),
            (format!("{usage}/limits"), Value::Null),
            (format!("{usage}/limits/1/percent_precise"), Value::Null),
        ];
        for (at, value) in cases {
            let mut settings = settings();
            *settings.pointer_mut(&at).unwrap() = value.clone();
            assert_eq!(read(&settings), None, "{at} = {value}");
        }
        for name in ["five_hour", "seven_day", "limits"] {
            let mut settings = settings();
            let limits = settings.pointer_mut(usage).unwrap();
            limits.as_object_mut().unwrap().remove(name);
            assert_eq!(read(&settings), None, "without {name}");
        }
    }

    #[test]
    fn a_reading_just_after_the_clock_was_read_counts_as_new() {
        let mut settings = settings();
        settings["cachedUsageUtilization"]["fetchedAtMs"] = json!((NOW + 8) * 1_000);
        assert_eq!(shared(&read(&settings).unwrap()), (0, 1_230, 460));
    }

    /// The offer keeps a limit in force, so it has to come from the file that has the reading.
    #[test]
    fn a_large_settings_file_still_says_that_a_reset_is_on_offer() {
        let dir = crate::claude_usage::test_dir();
        let file = dir.join(".claude.json");
        assert_eq!(written(&file, NOW), None);
        let mut settings = settings();
        settings["projects"]["/work"]["history"] = json!(["x".repeat(3 * 1024 * 1024)]);
        for offered in [false, true] {
            settings["cachedGrowthBookFeatures"] =
                json!({"tengu_cedar_ember": {"enabled": offered}});
            fs::write(&file, settings.to_string()).unwrap();
            let found = written(&file, NOW).unwrap();
            assert_eq!(shared(&found), (60, 1_230, 460));
            assert_eq!(found.report.five_hour_limit_reset_offered, Some(offered));
            assert_eq!(limit_reset_offered(&dir), Some(offered));
        }
        // Half a file, as a crash can leave it.
        fs::write(&file, &settings.to_string()[..200]).unwrap();
        assert_eq!(written(&file, NOW), None);
        assert_eq!(limit_reset_offered(&dir), None);
        // A file that is too large to read can say anything.
        fs::write(&file, settings.to_string()).unwrap();
        let large = File::options().write(true).open(&file).unwrap();
        large.set_len(LARGEST + 1).unwrap();
        assert_eq!(written(&file, NOW), None);
        assert_eq!(limit_reset_offered(&dir), None);
    }

    proptest! {
        #[test]
        fn a_reading_always_makes_sense(
            any_ms in any::<u64>(),
            any_now in any::<u64>(),
            near_ms in 0u64..2_000_000,
            session in prop_oneof![0.0..100.0, any::<f64>()],
            week in prop_oneof![0.0..100.0, any::<f64>()],
            resets in prop_oneof![Just(WEEK.to_owned()), "[0-9TZ:+-]{0,30}"],
        ) {
            for (fetched, now) in [(any_ms, any_now), ((NOW - 1_000) * 1_000 + near_ms, NOW)] {
                let mut settings = settings();
                let answer = &mut settings["cachedUsageUtilization"];
                answer["fetchedAtMs"] = json!(fetched);
                answer["utilization"]["five_hour"]["utilization_precise"] = json!(session);
                answer["utilization"]["seven_day"]["utilization_precise"] = json!(week);
                answer["utilization"]["seven_day"]["resets_at"] = json!(resets);
                let Ok(settings) = serde_json::from_value(settings) else {
                    continue;
                };
                if let Some(written) = reading(settings, now) {
                    let usage = written.report.snapshot;
                    prop_assert!(usage.observed_at_secs <= now);
                    for window in usage.five_hour.iter().chain(&usage.weekly) {
                        prop_assert!(window.used <= BasisPoints::FULL);
                        prop_assert!(window.resets_at_secs.is_none_or(|at| at > now));
                    }
                }
            }
        }
    }
}
