// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A package manager doesn't notify Vapor when it replaces a copy. Compare
//! working versions in the same installation. Never report a first sighting.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::event::{AppliedBy, version_or_unknown};
use crate::{App, Event, Loaded, Paths, Recorder, fsutil, time};

const BREW: &str = "brew-ready.json";
const DESKTOP: &str = "desktop-ready.json";

pub(crate) fn clear(paths: &Paths) {
    for name in [BREW, DESKTOP] {
        let _ = std::fs::remove_file(paths.state_dir.join(name));
    }
}

/// Sparkle's numeric bundle build is a local comparison only. A background
/// relaunch needs the same recent, approved installation as a manual one.
#[derive(Clone, Copy)]
pub enum DesktopUpdate {
    Installing(u64),
    Aborted,
    Ready(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    build: u64,
    started: u64,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    scope: String,
    version: String,
    installing: Option<Target>,
}

// The release workflow requires a stable workspace version. Never compare
// arbitrary suffixes, assume a prerelease is newer, or order versions as text.
fn release(version: &str) -> Option<[u32; 3]> {
    if version_or_unknown(version) == "unknown" {
        return None;
    }
    let mut parts = version.split('.');
    let mut next = || parts.next()?.parse().ok();
    Some([next()?, next()?, next()?])
}

impl Receipt {
    /// Keep the highest ready version. An older process or a rollback can't
    /// cause another copy of the same update to count twice.
    fn observe(&mut self, version: &str, mac: Option<DesktopUpdate>, now: u64) -> Option<Event> {
        let previous = release(&self.version)?;
        let current = release(version)?;
        if current < previous {
            return None;
        }
        let method = match mac {
            None => Some(AppliedBy::Brew),
            Some(DesktopUpdate::Installing(build)) => {
                self.installing = (current == previous && build != 0).then_some(Target {
                    build,
                    started: now,
                });
                return None;
            }
            Some(DesktopUpdate::Aborted) => {
                self.installing = None;
                return None;
            }
            Some(DesktopUpdate::Ready(build)) => self
                .installing
                .filter(|target| {
                    build != 0
                        && target.build == build
                        && now
                            .checked_sub(target.started)
                            .is_some_and(|age| age < crate::update::WINDOW)
                })
                .map(|_| AppliedBy::Sparkle),
        };
        self.installing = None;
        if current == previous {
            return None;
        }
        let from_version = std::mem::replace(&mut self.version, version.to_owned());
        Some(Event::UpdateApplied {
            from_version,
            to_version: version.to_owned(),
            method: method?,
        })
    }
}

impl Recorder {
    /// Call after the daemon has bound a listener and started serving.
    pub fn brew_ready(&self, program: &Path) {
        if self.app() == App::Daemon
            && self.context.install_method == "brew"
            && program.ends_with("bin/vapord")
            && let Some(folder) = crate::build::brew_formula(program, self.context.app_version)
        {
            self.package_observation(folder, None);
        }
    }

    /// The app reports readiness only upon receiving its first live snapshot.
    pub fn desktop_update(&self, helper: &Path, observation: DesktopUpdate) {
        if self.app() == App::Desktop
            && self.context.install_method == "unknown"
            && let Some(folder) = vapor_os::paths::app_helpers(helper)
        {
            self.package_observation(folder, Some(observation));
        }
    }

    fn package_observation(&self, folder: &Path, mac: Option<DesktopUpdate>) {
        let version = self.context.app_version;
        let Some(location) = folder.to_str() else {
            return;
        };
        if self.debug || release(version).is_none() {
            return;
        }
        self.with_enabled(|inner, install| {
            let Loaded::Found(consent) = &inner.consent else {
                return;
            };
            let path = self
                .paths
                .state_dir
                .join(if mac.is_some() { DESKTOP } else { BREW });
            let scope = fsutil::salted_sha256(&format!("{}{install}", consent.salt), location);
            let previous: Option<Receipt> = fsutil::load_receipt(&path);
            let mut seen = match previous {
                Some(value) if value.scope == scope && release(&value.version).is_some() => {
                    if mac.is_none() && value.version == version {
                        return;
                    }
                    value
                }
                _ if matches!(
                    mac,
                    Some(DesktopUpdate::Installing(_) | DesktopUpdate::Aborted)
                ) =>
                {
                    return;
                }
                _ => Receipt {
                    scope,
                    version: version.to_string(),
                    installing: None,
                },
            };
            let event = seen.observe(version, mac, time::now_secs());
            // Claim the version under the consent lock before appending.
            if let Ok(bytes) = serde_json::to_vec(&seen)
                && fsutil::write_private_atomic(&path, &bytes).is_ok()
                && let Some(event) = event
            {
                self.emit(inner, &event);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline() -> Receipt {
        Receipt {
            scope: String::new(),
            version: "1.0.0".into(),
            installing: None,
        }
    }

    #[test]
    fn every_sequence_of_six_launches_counts_only_new_highs() {
        let versions = ["1.0.0", "1.0.9", "1.0.10", "2.0.0"];
        for mut trace in 0..versions.len().pow(6) {
            let mut seen = baseline();
            let mut highest = 0;
            for _ in 0..6 {
                let next = trace % versions.len();
                trace /= versions.len();
                let result = seen.observe(versions[next], None, 0);
                assert_eq!(result.is_some(), next > highest);
                highest = highest.max(next);
                assert_eq!(seen.version, versions[highest]);
            }
        }
    }

    #[test]
    fn wrong_build_abort_or_an_expired_clock_can_never_confirm_sparkle() {
        use DesktopUpdate::{Aborted, Installing, Ready};
        let window = crate::update::WINDOW;
        for now in [0, 1, window, window + 1, u64::MAX] {
            for target in [Aborted, Installing(7), Installing(8)] {
                for actual in [7, 8] {
                    let mut seen = baseline();
                    seen.observe("1.0.0", Some(Installing(9)), 1);
                    seen.observe("1.0.0", Some(target), 1);
                    let confirmed = matches!(target, Installing(n) if n == actual)
                        && (1..=window).contains(&now);
                    assert_eq!(
                        seen.observe("1.0.1", Some(Ready(actual)), now).is_some(),
                        confirmed
                    );
                    assert!(seen.observe("1.0.2", Some(Ready(actual)), now).is_none());
                }
            }
        }
    }

    #[test]
    fn only_release_numbers_can_advance_the_baseline() {
        for raw in [
            "",
            "unknown",
            "1.0.0-rc.1",
            "1.0.0+name",
            "1.0",
            "1.02.0",
            "1.0.0.0",
        ] {
            assert!(release(raw).is_none());
        }
    }
}
