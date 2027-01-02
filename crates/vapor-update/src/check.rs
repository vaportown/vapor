// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The update check: the request to `vapor.town/api/update/check`, its answer, and what
//! this install does with it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::settings::Channel;
use crate::version::Version;

/// The endpoint base used when `VAPOR_UPDATE_URL` is not set.
pub const DEFAULT_BASE: &str = "https://vapor.town";
/// The manifest of the newest stable release, read when the endpoint cannot be reached.
pub const GITHUB_LATEST_MANIFEST: &str =
    "https://github.com/vaportown/vapor/releases/latest/download/vapor-release.json";

/// The manifest URL of release `version` on GitHub.
pub fn github_manifest_url(version: &Version) -> String {
    format!("https://github.com/vaportown/vapor/releases/download/v{version}/vapor-release.json")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Latest {
    pub version: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    pub manifest_url: String,
    #[serde(default)]
    pub notes_url: Option<String>,
    #[serde(default)]
    pub critical: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResponse {
    #[serde(default)]
    pub product: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub latest: Option<Latest>,
    #[serde(default = "full_rollout")]
    pub rollout_percent: u8,
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub min_supported: Option<String>,
    #[serde(default)]
    pub checked_at: Option<String>,
}

fn full_rollout() -> u8 {
    100
}

/// What the check asks about this install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query<'a> {
    pub os: &'a str,
    pub install: &'a str,
    pub channel: Channel,
    pub arch: &'a str,
    pub version: &'a Version,
}

/// `GET <base>/api/update/check?...` for this install. Every value is from a fixed set or
/// a parsed version, so none needs escaping.
pub fn check_url(base: &str, q: &Query<'_>) -> String {
    format!(
        "{}/api/update/check?product=vapor&version={}&channel={}&os={}&arch={}&install={}",
        base.trim_end_matches('/'),
        q.version,
        q.channel.as_str(),
        q.os,
        q.arch,
        q.install
    )
}

/// The `os` and `arch` names the check endpoint takes for this machine.
pub fn platform() -> (&'static str, &'static str) {
    (std::env::consts::OS, std::env::consts::ARCH)
}

/// This install's rollout bucket, 0 to 99: the first byte of `sha256(seed || "rollout")`
/// modulo 100.
pub fn rollout_bucket(seed: &[u8]) -> u8 {
    let mut hasher = Sha256::new();
    hasher.update(seed);
    hasher.update(b"rollout");
    hasher.finalize()[0] % 100
}

/// What to do after a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The installed version is the newest this install may take.
    Current,
    /// A newer release this install may take.
    Available {
        version: Version,
        manifest_url: String,
        critical: bool,
    },
    /// A newer release is rolling out and this install's turn has not come.
    Waiting { version: Version },
    /// The newest release is blocked; nothing to install.
    LatestBlocked { version: Version },
    /// The installed version is blocked: go back to the newest kept older version.
    RollBack,
}

/// Decides what `installed` should do with `answer`, for an install in rollout `bucket`.
pub fn decide(installed: &Version, answer: &CheckResponse, bucket: u8) -> Decision {
    let blocked = |v: &Version| {
        answer
            .blocked
            .iter()
            .filter_map(|b| Version::parse(b))
            .any(|b| &b == v)
    };
    use vapor_core::limits::{Release, Rollout};
    let candidate = answer
        .latest
        .as_ref()
        .and_then(|latest| Version::parse(&latest.version).map(|version| (version, latest)));
    let facts = Rollout {
        installed_blocked: blocked(installed),
        newer: candidate.as_ref().is_some_and(|(v, _)| v > installed),
        latest_blocked: candidate.as_ref().is_some_and(|(v, _)| blocked(v)),
        unsupported: answer
            .min_supported
            .as_deref()
            .and_then(Version::parse)
            .is_some_and(|min| installed < &min),
        critical: candidate
            .as_ref()
            .is_some_and(|(_, latest)| latest.critical),
    };
    let status = facts.status(bucket, answer.rollout_percent);
    match (status, candidate) {
        (Release::RollBack, _) => Decision::RollBack,
        (Release::Current, _) | (_, None) => Decision::Current,
        (Release::Blocked, Some((version, _))) => Decision::LatestBlocked { version },
        (Release::Waiting, Some((version, _))) => Decision::Waiting { version },
        (Release::Critical | Release::Available, Some((version, latest))) => Decision::Available {
            version,
            manifest_url: latest.manifest_url.clone(),
            critical: status == Release::Critical,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(raw: &str) -> Version {
        Version::parse(raw).unwrap()
    }

    fn answer(json: &str) -> CheckResponse {
        serde_json::from_str(json).unwrap()
    }

    const SAMPLE: &str = r#"{ "product": "vapor", "channel": "stable",
      "latest": { "version": "0.8.0", "publishedAt": "2026-12-09T00:00:00Z", "tag": "v0.8.0",
        "manifestUrl": "https://github.com/vaportown/vapor/releases/download/v0.8.0/vapor-release.json",
        "notesUrl": "https://github.com/vaportown/vapor/releases/tag/v0.8.0", "critical": false },
      "rolloutPercent": 100, "blocked": ["0.7.9"], "minSupported": "0.7.0", "checkedAt": "2026-12-09T00:00:00Z" }"#;

    #[test]
    fn parses_the_check_answer_and_builds_the_request() {
        let a = answer(SAMPLE);
        assert_eq!(a.latest.as_ref().unwrap().version, "0.8.0");
        assert_eq!(a.blocked, vec!["0.7.9"]);
        let url = check_url(
            "https://vapor.town/",
            &Query {
                version: &v("0.7.8"),
                channel: Channel::Stable,
                os: "macos",
                arch: "aarch64",
                install: "script",
            },
        );
        assert_eq!(
            url,
            "https://vapor.town/api/update/check?product=vapor&version=0.7.8&channel=stable&os=macos&arch=aarch64&install=script"
        );
        // A minimal answer is enough.
        assert_eq!(answer("{}").rollout_percent, 100);
    }

    #[test]
    fn takes_a_newer_release_and_refuses_a_downgrade() {
        let a = answer(SAMPLE);
        assert!(
            matches!(decide(&v("0.7.8"), &a, 0), Decision::Available { ref version, .. } if version == &v("0.8.0"))
        );
        assert_eq!(decide(&v("0.8.0"), &a, 0), Decision::Current);
        // A newer installed version never goes back to `latest`.
        assert_eq!(decide(&v("0.9.0"), &a, 0), Decision::Current);
    }

    #[test]
    fn a_blocked_installed_version_rolls_back_and_a_blocked_latest_is_never_taken() {
        let a = answer(SAMPLE);
        assert_eq!(decide(&v("0.7.9"), &a, 0), Decision::RollBack);
        let mut b = a.clone();
        b.blocked = vec!["0.8.0".into()];
        assert_eq!(
            decide(&v("0.7.8"), &b, 0),
            Decision::LatestBlocked {
                version: v("0.8.0")
            }
        );
    }

    #[test]
    fn rollout_holds_back_high_buckets_unless_critical_or_unsupported() {
        let mut a = answer(SAMPLE);
        a.rollout_percent = 10;
        assert!(matches!(
            decide(&v("0.7.8"), &a, 9),
            Decision::Available { .. }
        ));
        assert_eq!(
            decide(&v("0.7.8"), &a, 10),
            Decision::Waiting {
                version: v("0.8.0")
            }
        );
        a.latest.as_mut().unwrap().critical = true;
        assert!(matches!(
            decide(&v("0.7.8"), &a, 99),
            Decision::Available { critical: true, .. }
        ));
        a.latest.as_mut().unwrap().critical = false;
        assert!(matches!(
            decide(&v("0.6.0"), &a, 99),
            Decision::Available { critical: true, .. }
        ));
    }

    #[test]
    fn every_ordinary_rollout_adds_exactly_one_bucket_per_percentage_point() {
        let mut response = answer(SAMPLE);
        let installed = v("0.7.8");
        let mut offered = [false; 100];
        for percent in 0..=100 {
            response.rollout_percent = percent;
            for (bucket, available) in offered.iter_mut().enumerate() {
                let next = match decide(&installed, &response, bucket as u8) {
                    Decision::Available {
                        critical: false, ..
                    } => true,
                    Decision::Waiting { .. } => false,
                    other => panic!("unexpected rollout outcome {other:?}"),
                };
                assert!(
                    !*available || next,
                    "bucket {bucket} lost its offer at {percent}%"
                );
                *available = next;
            }
            assert_eq!(
                offered.iter().filter(|&&yes| yes).count(),
                usize::from(percent)
            );
        }
    }

    #[test]
    fn the_rollout_bucket_is_stable_and_in_range() {
        // Independent SHA-256 vectors pin each seed's bucket across releases.
        let ascending: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(rollout_bucket(&[0; 32]), 0);
        assert_eq!(rollout_bucket(&[7; 32]), 34);
        assert_eq!(rollout_bucket(&[42; 32]), 31);
        assert_eq!(rollout_bucket(&ascending), 54);
        assert!((0..=255u8).all(|s| rollout_bucket(&[s; 32]) < 100));
        assert!((0..=255u8).all(|s| rollout_bucket(&[s]) < 100));
    }
}
