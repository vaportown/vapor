// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A successful switch of the installer link and a ready daemon are separate
//! observations. Only the former creates a receipt. No attempt ID goes on the wire.

use std::io::Read;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use vapor_os::private_file;

use crate::event::version_or_unknown;
use crate::{App, Event, Inner, Paths, Recorder, UpdateMethod, fsutil, time};

const RECEIPT: &str = "update-pending.json";
const WINDOW: u64 = 7 * 86_400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    method: UpdateMethod,
    from_version: String,
    to_version: String,
}

impl Change {
    fn new(method: UpdateMethod, from: &str, to: &str) -> Self {
        Self {
            method,
            from_version: version_or_unknown(from),
            to_version: version_or_unknown(to),
        }
    }

    fn event(&self, outcome: Outcome) -> Event {
        Event::UpdateLifecycle(Lifecycle {
            change: self.clone(),
            outcome,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Started,
    Failed,
    Canceled,
    Ready,
    Superseded,
    Expired,
}

/// The fixed combinations for `update_lifecycle`. Errors, arguments, file
/// names, and the local receipt never enter the event.
// spec[impl telemetry.event.enumerated] spec[impl telemetry.event.never-content]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lifecycle {
    change: Change,
    outcome: Outcome,
}

impl Lifecycle {
    pub(crate) fn properties(&self) -> Map<String, Value> {
        let (stage, result) = match self.outcome {
            Outcome::Started => ("attempt", "started"),
            Outcome::Failed => ("install", "failed"),
            Outcome::Canceled => ("install", "canceled"),
            Outcome::Ready => ("restart", "ready"),
            Outcome::Superseded => ("restart", "superseded"),
            Outcome::Expired => ("restart", "expired"),
        };
        Map::from_iter([
            ("stage".into(), stage.into()),
            ("result".into(), result.into()),
            ("method".into(), self.change.method.as_str().into()),
            (
                "from_version".into(),
                self.change.from_version.clone().into(),
            ),
            ("to_version".into(), self.change.to_version.clone().into()),
        ])
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    install_id: String,
    change: Change,
    installed_at: u64,
    // Reinstalling the same version creates a fresh folder. Its name can
    // include a PID, so keep only a local fingerprint bound to the install.
    release: String,
}

enum Observation<'a> {
    Switched,
    Serving { version: &'a str, release: &'a str },
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Keep,
    Discard,
    Finish(Outcome),
}

impl Pending {
    fn load(paths: &Paths) -> Option<Self> {
        let file = private_file::open_regular(&paths.state_dir.join(RECEIPT)).ok()?;
        if !private_file::owned_private_regular(&file).ok()? {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(513).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 512 {
            return None;
        }
        let pending: Self = serde_json::from_slice(&bytes).ok()?;
        let c = &pending.change;
        (fsutil::is_uuid(&pending.install_id)
            && pending.release.len() == 64
            && pending.release.bytes().all(|b| b.is_ascii_hexdigit())
            && c.to_version != "unknown"
            && *c == Change::new(c.method, &c.from_version, &c.to_version))
        .then_some(pending)
    }

    fn decide(&self, install: &str, now: u64, observed: Observation<'_>) -> Decision {
        if self.install_id != install || now < self.installed_at {
            return Decision::Discard;
        }
        if now - self.installed_at >= WINDOW {
            return Decision::Finish(Outcome::Expired);
        }
        match observed {
            Observation::Switched => Decision::Finish(Outcome::Superseded),
            Observation::Serving { version, release }
                if version == self.change.to_version
                    && self.release == fsutil::salted_sha256(install, release) =>
            {
                Decision::Finish(Outcome::Ready)
            }
            Observation::Serving { .. } => Decision::Keep,
        }
    }
}

/// Discard any pending confirmation while holding the shared consent lock.
pub fn clear(paths: &Paths) {
    let _ = std::fs::remove_file(paths.state_dir.join(RECEIPT));
}

impl Recorder {
    fn observe_update(&self, inner: &Inner, install: &str, now: u64, observed: Observation<'_>) {
        if self.debug {
            return;
        }
        let Some(pending) = Pending::load(&self.paths) else {
            clear(&self.paths);
            return;
        };
        let decision = pending.decide(install, now, observed);
        // Claim before appending. A crash between the two loses an observation,
        // but a retry or another daemon cannot double count the same switch.
        if decision != Decision::Keep
            && std::fs::remove_file(self.paths.state_dir.join(RECEIPT)).is_ok()
            && let Decision::Finish(outcome) = decision
        {
            self.emit(inner, &pending.change.event(outcome));
        }
    }

    /// Called only for a ready daemon running from the active release folder.
    pub fn update_ready(&self, release: &str) {
        if self.app() == App::Daemon && !self.debug {
            self.with_enabled(|inner, install| {
                self.observe_update(
                    inner,
                    install,
                    time::now_secs(),
                    Observation::Serving {
                        version: self.context.app_version,
                        release,
                    },
                );
            });
        }
    }
}

/// One requested switch. Dropping the guard on an ordinary error records a
/// failure. An interruption that kills the process leaves an unpaired start.
#[must_use]
pub struct Attempt<'a> {
    active: Option<(&'a Recorder, String)>,
    change: Change,
}

impl<'a> Attempt<'a> {
    /// Pass only a published offer as the target. For a CLI argument or an
    /// unselected rollback target, wait for the switch to supply the version.
    pub fn start(
        recorder: Option<&'a Recorder>,
        method: UpdateMethod,
        from: &str,
        offer: Option<&str>,
    ) -> Self {
        let change = Change::new(method, from, offer.unwrap_or("unknown"));
        let active = recorder.and_then(|r| {
            r.with_enabled(|inner, install| {
                r.emit(inner, &change.event(Outcome::Started));
                (r, install.to_owned())
            })
        });
        Self { active, change }
    }

    fn finish(&mut self, outcome: Outcome) {
        if let Some((recorder, started)) = self.active.take() {
            recorder.with_enabled(|inner, install| {
                if install == started {
                    recorder.emit(inner, &self.change.event(outcome));
                }
            });
        }
    }

    /// The person declined the prompt or withdrew permission.
    pub fn canceled(mut self) {
        self.finish(Outcome::Canceled);
    }

    /// Call after activation under the install lock. Use the versions seen
    /// under that lock, even if a concurrent install changed the starting one.
    pub fn applied(mut self, from: &str, to: &str, release: &str) {
        let Some((recorder, started)) = self.active.take() else {
            return;
        };
        recorder.with_enabled(|inner, install| {
            if install != started {
                return;
            }
            let change = Change::new(self.change.method, from, to);
            let now = time::now_secs();
            recorder.observe_update(inner, install, now, Observation::Switched);
            recorder.emit(
                inner,
                &Event::UpdateApplied {
                    from_version: change.from_version.clone(),
                    to_version: change.to_version.clone(),
                    method: change.method,
                },
            );
            if recorder.debug || change.to_version == "unknown" {
                return;
            }
            let pending = Pending {
                install_id: install.to_owned(),
                change,
                installed_at: now,
                release: fsutil::salted_sha256(install, release),
            };
            if let Ok(bytes) = serde_json::to_vec(&pending) {
                let _ =
                    fsutil::write_private_atomic(&recorder.paths.state_dir.join(RECEIPT), &bytes);
            }
        });
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.finish(Outcome::Failed);
        }
    }
}

#[cfg(test)]
#[path = "update_tests.rs"]
mod tests;
