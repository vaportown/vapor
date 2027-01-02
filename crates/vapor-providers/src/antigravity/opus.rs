// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Only Antigravity can offer Opus on the same login as a refused Gemini turn.
//! This choice must not add an Antigravity route for another client's Opus models.
use super::parse_agy_models;
use crate::mission_routing::{EFFORTS, capture};
use std::process::Command;
use std::time::{Duration, Instant};
use vapor_core::mission_routing::ModelFamily;
use vapor_proto::{BasisPoints, QuotaGroup, UsageSnapshot};

/// The provider's refusal establishes the Gemini limit. A remaining balance in
/// the Gemini summary cannot establish whether a Claude turn is available.
fn available_group(usage: &UsageSnapshot, now: u64) -> Option<&QuotaGroup> {
    if now.checked_sub(usage.observed_at_secs)? > 15 * 60 {
        return None;
    }
    let mut candidates = usage.groups.iter().filter(|group| {
        matches!(
            group.name.trim().to_ascii_lowercase().as_str(),
            "3p" | "claude and gpt models"
        )
    });
    let group = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    for window in [group.five_hour.as_ref()?, group.weekly.as_ref()?] {
        if window.used >= BasisPoints::FULL || window.resets_at_secs.is_some_and(|t| t <= now) {
            return None;
        }
    }
    Some(group)
}

/// Match exact numeric releases and the effort variants the CLI advertised.
/// Neither a display label nor the name of another model goes into a prompt.
fn opus_rank(group: &QuotaGroup, model: &str) -> Option<(Vec<u32>, usize)> {
    let (release, effort) = model
        .rsplit_once('-')
        .and_then(|(id, effort)| {
            EFFORTS
                .iter()
                .position(|s| *s == effort)
                .map(|n| (id, n + 1))
        })
        .unwrap_or((model, 0));
    let (ModelFamily::Opus, version) = ModelFamily::release(release)? else {
        return None;
    };
    let version_label = release.strip_prefix("claude-opus-")?.replace('-', ".");
    let label = format!("Claude Opus {version_label}");
    if !group.models.is_empty()
        && !group
            .models
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&label) || name == release || name == model)
    {
        return None;
    }
    Some((version, effort))
}

fn select(group: &QuotaGroup, catalog: &str) -> Option<String> {
    parse_agy_models(catalog)
        .into_iter()
        .filter_map(|m| Some((opus_rank(group, &m.id)?, m.id)))
        .max()
        .map(|(_, id)| id)
}

/// A current reading with room in both of Antigravity's Claude windows.
/// Without this reading the caller can go straight to the ordinary handoff.
pub struct OpusAllowance<'a>(&'a QuotaGroup);

impl<'a> OpusAllowance<'a> {
    pub fn read(usage: &'a UsageSnapshot, now: u64) -> Option<Self> {
        available_group(usage, now).map(Self)
    }

    /// Recheck a catalog entry without launching the CLI again.
    pub fn includes(&self, model: &str) -> bool {
        opus_rank(self.0, model).is_some()
    }

    /// Pick from the active client's catalog without changing its preferred model.
    pub fn advertised_model(
        &self,
        account: &vapor_proto::AccountRecord,
        program: &str,
        cwd: &str,
        home: Option<&str>,
    ) -> Option<String> {
        let mut command = if account.has_agy_profile() {
            let local = vapor_os::paths::local_client_home()?;
            crate::agy_profile::local_config(&local, account).ok()?;
            crate::agy_profile::verified_command_in(
                &local,
                account,
                program,
                Duration::from_secs(2),
            )
            .ok()?
        } else {
            let mut command = Command::new(program);
            command.envs(crate::proxy::client().ok()?);
            if let Some(home) = home {
                command.env("HOME", home);
            }
            command
        };
        command
            .current_dir(cwd)
            .arg("models")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("AGY_CLI_HIDE_ACCOUNT_INFO", "true");
        let catalog = capture(&mut command, None, Instant::now() + Duration::from_secs(2)).ok()?;
        select(self.0, &catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antigravity::parse_agy_usage_json;

    fn usage() -> UsageSnapshot {
        parse_agy_usage_json(r#"{"command":{"data":{"groups":[
            {"name":"Gemini Models","description":"Models within this group: Gemini 4 Neon","buckets":[
              {"id":"gemini-5h","remaining_fraction":0.95},{"id":"gemini-weekly","remaining_fraction":0}]},
            {"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5","buckets":[
              {"id":"3p-5h","remaining_fraction":0.4},{"id":"3p-weekly","remaining_fraction":0.3}]}
        ]}}}"#, 1200).unwrap()
    }

    #[test]
    fn opus_requires_a_current_independent_balance_in_both_windows() {
        let mut reading = usage();
        assert_eq!(reading.weekly.as_ref().unwrap().used, BasisPoints::FULL);
        let allowance = OpusAllowance::read(&reading, 1200).unwrap();
        assert!(allowance.includes("claude-opus-5-5-high"));
        assert!(!allowance.includes("claude-sonnet-5-5-high"));
        assert!(available_group(&reading, 1199).is_none());
        assert!(available_group(&reading, 2101).is_none());
        for weekly in [true, false] {
            let mut copy = reading.clone();
            let group = copy.groups.iter_mut().find(|g| g.name == "3p").unwrap();
            let w = if weekly {
                &mut group.weekly
            } else {
                &mut group.five_hour
            };
            w.as_mut().unwrap().used = BasisPoints::FULL;
            assert!(OpusAllowance::read(&copy, 1200).is_none());
        }
        let third = reading.groups.iter_mut().find(|g| g.name == "3p").unwrap();
        third.weekly.as_mut().unwrap().resets_at_secs = Some(1200);
        assert!(available_group(&reading, 1200).is_none());
        reading
            .groups
            .iter_mut()
            .find(|g| g.name == "3p")
            .unwrap()
            .weekly = None;
        assert!(available_group(&reading, 1200).is_none());
        reading.groups.retain(|g| g.name != "3p");
        assert!(available_group(&reading, 1200).is_none());
    }

    #[test]
    fn only_an_advertised_opus_release_can_replace_gemini() {
        let usage = usage();
        let mut group = available_group(&usage, 1201).unwrap().clone();
        let other = "claude-sonnet-5-5-high\tClaude Sonnet 5.5\n\
            gpt-6.3-astra-max\tAstra\n\
            claude-opus-5-6-preview\tClaude Opus 5.6\n\
            claude-opus-5-5-high /clear\tClaude Opus\n\
            gemini-4-carbon-high\tClaude Opus\n";
        assert_eq!(select(&group, other), None);
        let catalog = format!(
            "{other}claude-opus-5-6-low\tClaude Opus 5.6 (Low)\n\
            claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
            claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n"
        );
        assert_eq!(
            select(&group, &catalog).as_deref(),
            Some("claude-opus-5-5-high")
        );
        group.models = vec!["Claude Sonnet 5.5".into()];
        assert_eq!(select(&group, &catalog), None);
        group.models.push("Claude Opus 5.5".into());
        group.models.push("Claude Opus 5.6".into());
        assert_eq!(
            select(&group, &catalog).as_deref(),
            Some("claude-opus-5-6-low")
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(96))]
        #[test]
        fn catalog_never_turns_a_label_or_partial_identifier_into_an_opus_command(
            other in ".{0,64}",
            tail in "[a-zA-Z0-9./ +_-]{0,22}",
            allow in proptest::bool::ANY
        ) {
            let usage = usage();
            let group = available_group(&usage, 1201).unwrap();
            let listed = if allow { "claude-opus-5-5-high\tOpus\n" } else { "" };
            let raw = format!("{other}\tClaude Opus 5.5\nclaude-opus-5-5-high/{tail}\tOpus\n{listed}");
            let picked = select(group, &raw);
            if allow {
                proptest::prop_assert_eq!(picked.as_deref(), Some("claude-opus-5-5-high"));
            }
            if let Some(id) = picked {
                proptest::prop_assert!(raw.lines().any(|line| line.split_once('\t').is_some_and(|(key, _)| key.trim() == id)));
                proptest::prop_assert!(id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.')));
                proptest::prop_assert!(id == "claude-opus-5-5" || id == "claude-opus-5.5" ||
                    EFFORTS.iter().any(|level| id.strip_suffix(level).is_some_and(|prefix|
                        matches!(prefix, "claude-opus-5-5-" | "claude-opus-5.5-"))));
            }
        }
    }
}
