// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Checking for, verifying, installing, and rolling back Vapor releases.
//!
//! A release is installed only from a `vapor-release.json` signed by a key in
//! [`keys::RELEASE_KEYS`], only when it is newer than the installed one, and only from
//! an archive whose size and SHA-256 that manifest lists. A check excludes the
//! releases the update service lists as withdrawn. If that list is unavailable,
//! manual rollback warns the person and can select a withdrawn release.
//! Automatic rollback needs a script install with release folders and auto mode.
//! A package-managed copy reports the command that updates it.

pub mod check;
pub mod fetch;
pub mod install;
pub mod keys;
pub mod layout;
pub mod manifest;
mod rollback;
pub mod settings;
pub mod state;
pub mod version;

use std::fmt;
use std::path::{Path, PathBuf};
use vapor_telemetry::{UpdateMethod, update::Attempt};

use check::{CheckResponse, Decision, Query};
use fetch::Fetch;
use install::{InstallMethod, Receipt};
use layout::Layout;
use manifest::{MANIFEST_LIMIT, Manifest};
use settings::{Channel, Settings};
use state::UpdateState;
use version::Version;

/// The largest release archive this client downloads.
pub const ARCHIVE_LIMIT: u64 = 256 * 1024 * 1024;
const CHECK_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// This build carries no release signing key.
    NotProvisioned,
    /// The release publishes no signature beside its manifest.
    NoSignedManifest,
    BadSignature,
    Malformed(String),
    ChecksumMismatch {
        name: String,
    },
    NoArtifact {
        target: String,
    },
    Downgrade {
        installed: String,
        offered: String,
    },
    Blocked(String),
    NotFound(String),
    Network(String),
    Io(String),
    NotAllowed(String),
    /// The install keeps plain files in a shared folder, which only the installer changes.
    PlainLayout(PathBuf),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotProvisioned => write!(
                f,
                "updates are not yet provisioned: this build carries no release signing key, so it installs no release"
            ),
            Self::NoSignedManifest => write!(
                f,
                "no signed manifest: the release publishes no vapor-release.json signature"
            ),
            Self::BadSignature => write!(
                f,
                "the release manifest's signature does not match any release key in this build"
            ),
            Self::Malformed(what) => write!(f, "unexpected release contents: {what}"),
            Self::ChecksumMismatch { name } => write!(
                f,
                "{name} does not match the size and SHA-256 in the signed manifest"
            ),
            Self::NoArtifact { target } => write!(f, "the release has no archive for {target}"),
            Self::Downgrade { installed, offered } => write!(
                f,
                "{offered} is not newer than the installed {installed}; use `vapor update --rollback` to go back to a kept release"
            ),
            Self::Blocked(v) => write!(f, "release {v} is blocked and is never installed"),
            Self::NotFound(url) => write!(f, "not found: {url}"),
            Self::Network(why) | Self::Io(why) => write!(f, "{why}"),
            Self::NotAllowed(url) => write!(f, "refusing to download from {url}"),
            Self::PlainLayout(dir) => write!(
                f,
                "Vapor in {} is installed as plain files (as root, or outside your home folder), which `vapor update` does not change; run the installer again to update it",
                dir.display()
            ),
        }
    }
}

/// Everything an update needs to know about this machine and install.
#[derive(Clone, Debug)]
pub struct Context {
    pub layout: Layout,
    pub config_dir: PathBuf,
    /// Install receipts follow the installation, even when config.toml is in XDG.
    pub receipt_dir: PathBuf,
    pub state_dir: PathBuf,
    /// The release archive target to install.
    pub target: String,
    /// The version of the running program.
    pub running: Version,
    pub method: InstallMethod,
    pub settings: Settings,
    /// The install keeps plain files, not links into release folders: the installer's
    /// layout as root or for an install folder outside HOME.
    pub plain: bool,
}

impl Context {
    /// This process's install, from its environment and folders.
    pub fn discover(running: &str) -> Result<Self, String> {
        let running = Version::parse(running).ok_or("this build has no release version")?;
        let folders = vapor_os::paths::Folders::current().ok_or("HOME is not set")?;
        let env = |name: &str| std::env::var(name).ok();
        let config_dir = vapor_os::paths::settings_dir().ok_or("HOME is not set")?;
        let receipt = Receipt::load(&folders.config);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let bin_dir = env("VAPOR_INSTALL_DIR")
            .filter(|d| !d.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| receipt.as_ref().map(|r| r.install_dir.clone()))
            .unwrap_or_else(|| home.join(".local").join("bin"));
        let layout = Layout {
            data_dir: folders.data.clone(),
            bin_dir,
        };
        let exe = std::env::current_exe().unwrap_or_default();
        let canonical = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
        let managed_by = env("VAPOR_MANAGED_BY");
        let method = install::detect(&install::Evidence {
            managed_by: managed_by.as_deref(),
            receipt: receipt.as_ref(),
            exe: &exe,
            canonical_exe: &canonical,
            install_dir: &layout.bin_dir,
            versions_dir: &layout.versions_dir(),
        });
        const TARGETS: &[&str] = &[
            "aarch64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
        ];
        let target = receipt
            .as_ref()
            .and_then(|r| TARGETS.iter().find(|t| **t == r.target).copied())
            .or_else(vapor_os::update::release_target)
            .unwrap_or("unknown")
            .to_string();
        // The release runtime dispatches vapor and vapord by their invocation name.
        if std::env::args_os().next().is_some_and(|name| {
            Path::new(&name)
                .file_name()
                .is_some_and(|name| name == "vapord")
        }) {
            rollback::resume(&layout, &config_dir, &folders.state, &running);
        }
        let config = std::fs::read_to_string(config_dir.join("config.toml")).ok();
        let settings = Settings::resolve(env, config.as_deref(), method);
        let canonical_home = std::fs::canonicalize(&home).unwrap_or(home.clone());
        let canonical_bin =
            std::fs::canonicalize(&layout.bin_dir).unwrap_or_else(|_| layout.bin_dir.clone());
        let plain = receipt
            .as_ref()
            .is_some_and(|r| r.layout.as_deref() == Some("plain"))
            || vapor_os::update::is_root() == Some(true)
            || home.as_os_str().is_empty()
            || canonical_home == Path::new("/")
            || !canonical_bin.starts_with(&canonical_home);
        Ok(Self {
            layout,
            config_dir,
            receipt_dir: folders.config,
            state_dir: folders.state,
            target,
            running,
            method,
            settings,
            plain,
        })
    }

    /// Reload the person's choices without repeating startup or undoing a rollback.
    pub fn refresh_settings(&mut self) -> std::io::Result<bool> {
        let choices = Settings::preferences(&self.config_dir, self.method)?;
        let changed = choices != (self.settings.mode, self.settings.channel);
        (self.settings.mode, self.settings.channel) = choices;
        Ok(changed)
    }

    /// Restores automatic updates paused by an earlier manual rollback once `self.running`
    /// is active at a newer release than the rollback target.
    pub fn resume_rollback(&self) {
        rollback::resume(
            &self.layout,
            &self.config_dir,
            &self.state_dir,
            &self.running,
        );
    }

    fn confirm_auto(&self) -> Result<(), UpdateError> {
        if self.installed() != self.running {
            return Err(UpdateError::Io(
                "Vapor changed during the update check".into(),
            ));
        }
        if !self.settings.background_checks()
            || self.settings.mode != settings::Mode::Auto
            || Settings::preferences(&self.config_dir, self.method).ok()
                != Some((settings::Mode::Auto, self.settings.channel))
        {
            return Err(UpdateError::Io(
                "Check the update settings in config.toml".into(),
            ));
        }
        Ok(())
    }

    /// The installed release: the one `current` names, or the running program's.
    pub fn installed(&self) -> Version {
        self.layout
            .current_version()
            .unwrap_or_else(|| self.running.clone())
    }

    /// This install's rollout bucket, from a random `rollout_seed` kept in the update
    /// state. The seed never leaves the machine and is separate from telemetry.
    pub fn rollout_bucket(&self) -> u8 {
        let mut state = UpdateState::load(&self.state_dir);
        let seed = match state.rollout_seed.as_deref().and_then(unhex) {
            Some(seed) => seed,
            None => {
                let mut bytes = [0u8; 32];
                let _ =
                    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
                state.rollout_seed = Some(manifest::hex(&bytes));
                let _ = state.save(&self.state_dir);
                bytes.to_vec()
            }
        };
        check::rollout_bucket(&seed)
    }
}

/// What a check found and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub decision: Decision,
    /// The releases the endpoint says are blocked; none when GitHub was read instead.
    pub blocked: Vec<Version>,
    /// False when vapor.town could not be reached and GitHub's latest release was read.
    pub from_endpoint: bool,
}

pub struct Updater<'a> {
    pub ctx: &'a Context,
    pub fetch: &'a dyn Fetch,
    pub keys: &'a [&'a str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rollback {
    Manual,
    Withdrawn,
    Automatic,
}

impl Updater<'_> {
    /// Asks the check endpoint what this install should do; when it cannot be reached,
    /// reads the newest stable release's signed manifest from GitHub instead.
    pub fn check(&self, channel: Channel) -> Result<Checked, UpdateError> {
        let installed = self.ctx.installed();
        let (os, arch) = check::platform();
        let url = check::check_url(
            &self.ctx.settings.base_url,
            &Query {
                version: &installed,
                channel,
                os,
                arch,
                install: self.ctx.method.as_str(),
            },
        );
        let answer = self.fetch.get(&url, CHECK_LIMIT).and_then(|body| {
            serde_json::from_slice::<CheckResponse>(&body)
                .map_err(|e| UpdateError::Malformed(format!("update check answer: {e}")))
        });
        match answer {
            Ok(answer) => Ok(Checked {
                decision: check::decide(&installed, &answer, self.ctx.rollout_bucket()),
                blocked: answer
                    .blocked
                    .iter()
                    .filter_map(|b| Version::parse(b))
                    .collect(),
                from_endpoint: true,
            }),
            Err(endpoint_error) => {
                let manifest = match self.manifest(check::GITHUB_LATEST_MANIFEST) {
                    Ok(manifest) => manifest,
                    Err(UpdateError::NotProvisioned) => return Err(endpoint_error),
                    Err(e) => return Err(e),
                };
                let version = manifest.parsed_version()?;
                let decision = if version > installed {
                    Decision::Available {
                        version,
                        manifest_url: check::GITHUB_LATEST_MANIFEST.to_string(),
                        critical: false,
                    }
                } else {
                    Decision::Current
                };
                Ok(Checked {
                    decision,
                    blocked: Vec::new(),
                    from_endpoint: false,
                })
            }
        }
    }

    /// Downloads the manifest at `url` and its `.sig`, and checks the signature.
    pub fn manifest(&self, url: &str) -> Result<Manifest, UpdateError> {
        if self.keys.is_empty() {
            return Err(UpdateError::NotProvisioned);
        }
        if !fetch::allowed(url, &self.ctx.settings.base_url) {
            return Err(UpdateError::NotAllowed(url.to_string()));
        }
        let bytes = self.fetch.get(url, MANIFEST_LIMIT)?;
        let signature = match self.fetch.get(&format!("{url}.sig"), MANIFEST_LIMIT) {
            Err(UpdateError::NotFound(_)) => return Err(UpdateError::NoSignedManifest),
            other => other?,
        };
        manifest::verify_signed(&bytes, &signature, self.keys)
    }

    /// Installs the release `manifest` describes and makes it current. Refuses one that
    /// is not newer than the installed release, and one in `blocked`. The installed
    /// release is read again once the update lock is held, so an install that finished
    /// meanwhile is never replaced by an older one.
    pub fn install(
        &self,
        manifest: &Manifest,
        blocked: &[Version],
    ) -> Result<Version, UpdateError> {
        let attempt = self.attempt(UpdateMethod::Manual, Some(&manifest.version));
        self.install_release(manifest, blocked, false, attempt)
    }

    fn attempt(&self, method: UpdateMethod, offer: Option<&str>) -> Attempt<'static> {
        Attempt::start(
            vapor_telemetry::global(),
            method,
            &self.ctx.installed().to_string(),
            offer,
        )
    }

    /// The CLI opens the attempt before asking for confirmation. Keep it
    /// alive across manifest verification, even if the download fails.
    pub fn install_manual(
        &self,
        manifest_url: &str,
        blocked: &[Version],
        attempt: Attempt<'_>,
    ) -> Result<Version, UpdateError> {
        self.install_release(&self.manifest(manifest_url)?, blocked, false, attempt)
    }

    fn install_release(
        &self,
        manifest: &Manifest,
        blocked: &[Version],
        background: bool,
        attempt: Attempt<'_>,
    ) -> Result<Version, UpdateError> {
        let version = manifest.parsed_version()?;
        if blocked.contains(&version) {
            return Err(UpdateError::Blocked(version.to_string()));
        }
        self.newer_than_installed(&version)?;
        if self.ctx.plain {
            return Err(UpdateError::PlainLayout(self.ctx.layout.bin_dir.clone()));
        }
        let artifact =
            manifest
                .artifact_for(&self.ctx.target)
                .ok_or_else(|| UpdateError::NoArtifact {
                    target: self.ctx.target.clone(),
                })?;
        if !fetch::allowed(&artifact.url, &self.ctx.settings.base_url) {
            return Err(UpdateError::NotAllowed(artifact.url.clone()));
        }
        let layout = &self.ctx.layout;
        let _lock = Lock::take(&layout.data_dir)?;
        let from = self.newer_than_installed(&version)?;
        // A rollback can finish while a daemon with cached auto mode waits for the lock.
        if background && let Err(error) = self.ctx.confirm_auto() {
            attempt.canceled();
            return Err(error);
        }
        let download = layout
            .data_dir
            .join(format!(".download-{}.tar.gz", std::process::id()));
        // After a restart in place, the curl of the release before can still be writing here.
        let _ = std::fs::remove_file(&download);
        let result = (|| {
            self.fetch
                .download(&artifact.url, &download, artifact.size.min(ARCHIVE_LIMIT))?;
            manifest::verify_artifact(&download, artifact)?;
            let release = layout.stage(&version, &download)?;
            if background && let Err(error) = self.ctx.confirm_auto() {
                // Only this attempt's new folder, while holding the install lock.
                let _ = std::fs::remove_dir_all(layout.release_dir(&release));
                attempt.canceled();
                return Err(error);
            }
            layout.activate(&release)?;
            attempt.applied(&from.to_string(), &version.to_string(), &release.name);
            Ok(())
        })();
        let _ = std::fs::remove_file(&download);
        result?;
        self.after_switch(&version);
        Ok(version)
    }

    fn newer_than_installed(&self, version: &Version) -> Result<Version, UpdateError> {
        let installed = self.ctx.installed();
        if version <= &installed {
            return Err(UpdateError::Downgrade {
                installed: installed.to_string(),
                offered: version.to_string(),
            });
        }
        Ok(installed)
    }

    /// A withdrawal leaves automatic updates on so the next fix can install.
    pub fn rollback(&self, blocked: &[Version]) -> Result<(Version, Version), UpdateError> {
        self.switch_back(blocked, Rollback::Withdrawn)
            .map(|(from, to, _)| (from, to))
    }

    /// Returns whether the older daemon will leave the chosen release in place.
    pub fn manual_rollback(
        &self,
        blocked: &[Version],
    ) -> Result<(Version, Version, bool), UpdateError> {
        self.switch_back(blocked, Rollback::Manual)
    }

    fn switch_back(
        &self,
        blocked: &[Version],
        cause: Rollback,
    ) -> Result<(Version, Version, bool), UpdateError> {
        let attempt = self.attempt(UpdateMethod::Rollback, None);
        if self.ctx.plain {
            return Err(UpdateError::PlainLayout(self.ctx.layout.bin_dir.clone()));
        }
        let layout = &self.ctx.layout;
        let _lock = Lock::take(&layout.data_dir)?;
        let from = self.ctx.installed();
        let manual = cause == Rollback::Manual;
        if !manual && !blocked.contains(&from) {
            return Err(UpdateError::Io(format!(
                "Vapor {from} has not been withdrawn"
            )));
        }
        // A plain-file install is kept as a release folder when `activate` switches away.
        let to = layout.rollback_target(&from, blocked).ok_or_else(|| {
            UpdateError::Io(format!(
                "no release older than {from} that is not blocked is kept to roll back to"
            ))
        })?;
        if cause == Rollback::Automatic
            && let Err(error) = self.ctx.confirm_auto()
        {
            attempt.canceled();
            return Err(error);
        }
        let pause = if manual {
            self.ctx.pause_updates(&from, &to.version).ok()
        } else {
            None
        };
        if let Err(error) = layout.activate(&to) {
            // Linking individual commands can fail after current has switched.
            if self.ctx.installed() == from
                && let Some(earlier) = pause
            {
                let _ = self.ctx.cancel_pause(earlier);
            }
            return Err(error);
        }
        attempt.applied(&from.to_string(), &to.version.to_string(), &to.name);
        self.after_switch(&to.version);
        Ok((from, to.version, pause.is_some()))
    }

    /// Records the switch in the receipt and removes releases no longer kept. Runs
    /// holding the update lock.
    fn after_switch(&self, version: &Version) {
        let receipt = Receipt {
            install_method: InstallMethod::Script.as_str().to_string(),
            install_dir: self.ctx.layout.bin_dir.clone(),
            version: version.to_string(),
            target: self.ctx.target.clone(),
            installed_at: rfc3339(now_secs()),
            layout: Some("linked".into()),
        };
        let _ = receipt.save(&self.ctx.receipt_dir);
        self.ctx
            .layout
            .prune(std::slice::from_ref(&self.ctx.running));
    }
}

/// How a check ended, for usage telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Blocked,
    Error,
    Current,
    Available,
}

impl CheckOutcome {
    pub fn of(result: &Result<Checked, UpdateError>) -> Self {
        match result {
            Err(_) => Self::Error,
            Ok(c) => match c.decision {
                Decision::Current | Decision::Waiting { .. } => Self::Current,
                Decision::Available { .. } => Self::Available,
                Decision::LatestBlocked { .. } | Decision::RollBack => Self::Blocked,
            },
        }
    }
}

/// A release switch: from, to, and whether it was a rollback from a blocked release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub from: Version,
    pub to: Version,
    pub rollback: bool,
}

/// What one background check did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Background {
    /// Offered to this install but not installed by the check.
    pub available: Option<Version>,
    /// A line for the daemon's log, when something happened worth saying.
    pub line: Option<String>,
    /// How the check ended; `None` when no check ran.
    pub checked: Option<CheckOutcome>,
    /// The switch it made, if any.
    pub switched: Option<Switch>,
}

/// One background check, as `vapord` runs it: records what it found for the command
/// line, and in `auto` mode installs a newer release (or rolls back from a blocked one)
/// for an installer copy with release folders. A release it may not install is logged
/// once per release.
pub fn background_check(ctx: &Context, fetch: &dyn Fetch, keys: &[&str]) -> Background {
    if !ctx.settings.background_checks() {
        return Background::default();
    }
    let updater = Updater { ctx, fetch, keys };
    let auto = ctx.settings.mode == settings::Mode::Auto
        && ctx.method == InstallMethod::Script
        && ctx.installed() == ctx.running;
    let result = updater.check(ctx.settings.channel);
    // A first check can save a rollout seed. Read its state before recording the outcome.
    let mut state = UpdateState::load(&ctx.state_dir);
    let mut out = Background {
        checked: Some(CheckOutcome::of(&result)),
        ..Background::default()
    };
    let installed_before = ctx.installed();
    out.line = match result {
        Err(e) => {
            state.last_result = Some(format!("check failed: {e}"));
            None
        }
        Ok(checked) => match checked.decision {
            Decision::Available {
                version,
                manifest_url,
                ..
            } => {
                out.available = Some(version.clone());
                let attempt = (auto && !ctx.plain).then(|| {
                    let progress = updater.attempt(UpdateMethod::Auto, Some(&version.to_string()));
                    updater
                        .manifest(&manifest_url)
                        .and_then(|m| updater.install_release(&m, &checked.blocked, true, progress))
                });
                let attempt = match attempt {
                    None if auto => Some(Err(UpdateError::PlainLayout(ctx.layout.bin_dir.clone()))),
                    other => other,
                };
                match attempt {
                    Some(Ok(v)) => {
                        out.available = None;
                        state.available = None;
                        state.noted = None;
                        state.installed = Some(v.to_string());
                        state.last_result = Some(format!("installed {v}"));
                        out.switched = Some(Switch {
                            from: installed_before.clone(),
                            to: v.clone(),
                            rollback: false,
                        });
                        Some(format!("installed Vapor {v}"))
                    }
                    Some(Err(e)) => {
                        state.available = Some(version.to_string());
                        state.last_result =
                            Some(format!("{version} available; not installed: {e}"));
                        // A plain-file install can never update itself, so it says so once per
                        // release; any other failure is logged every time it happens.
                        let first = state.noted.as_deref() != Some(version.to_string().as_str());
                        let plain = matches!(e, UpdateError::PlainLayout(_));
                        if plain {
                            state.noted = Some(version.to_string());
                        }
                        (first || !plain).then(|| {
                            format!("Vapor {version} is available but was not installed: {e}")
                        })
                    }
                    None => {
                        state.available = Some(version.to_string());
                        state.last_result = Some(format!("{version} available"));
                        None
                    }
                }
            }
            Decision::RollBack if auto && !ctx.plain => match updater
                .switch_back(&checked.blocked, Rollback::Automatic)
            {
                Ok((from, to, _)) => {
                    state.installed = Some(to.to_string());
                    state.last_result = Some(format!("rolled back from withdrawn {from} to {to}"));
                    let line = format!("Vapor {from} was withdrawn; rolled back to {to}");
                    out.switched = Some(Switch {
                        from,
                        to,
                        rollback: true,
                    });
                    Some(line)
                }
                Err(e) => {
                    state.last_result = Some(format!("withdrawn release; rollback failed: {e}"));
                    Some(format!(
                        "this release was withdrawn and rollback failed: {e}"
                    ))
                }
            },
            Decision::RollBack => {
                state.last_result = Some("this release was withdrawn".into());
                None
            }
            Decision::Current | Decision::Waiting { .. } | Decision::LatestBlocked { .. } => {
                state.available = None;
                state.last_result = Some("current".into());
                None
            }
        },
    };
    state.last_check_secs = now_secs();
    let _ = state.save(&ctx.state_dir);
    out
}

/// Only one update changes the folders at a time: an exclusive `flock` on the data
/// folder's `.update.lock`, the lock `scripts/install.sh` takes too. Closing the file,
/// including when the process ends, releases it; the file itself stays.
struct Lock(#[allow(dead_code)] std::fs::File);

impl Lock {
    fn take(data_dir: &Path) -> Result<Self, UpdateError> {
        std::fs::create_dir_all(data_dir).map_err(|e| UpdateError::Io(e.to_string()))?;
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(data_dir.join(".update.lock"))
            .map_err(|e| UpdateError::Io(e.to_string()))?;
        vapor_os::update::lock_exclusive(&file)
            .map_err(|e| UpdateError::Io(format!("could not lock the update: {e}")))?;
        Ok(Self(file))
    }
}

/// Writes `bytes` to `path` through a temporary file renamed over it.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use vapor_os::private_file::{self, Create};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // The process id stays the same when a daemon starts the next release in its own place, so a
    // file left half written there would block every later write.
    let mut tag = [0u8; 8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut tag);
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", manifest::hex(&tag)));
    let mut file = private_file::open(&tmp, Create::New)?;
    file.write_all(bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || text.is_empty() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

pub use vapor_os::time::{now_secs, rfc3339};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::tests::Fake;
    use crate::layout::tests::{fake_archive, layout, v};
    use crate::manifest::tests::{key, sign};
    use sha2::Digest;
    use vapor_telemetry::{App, Paths, Recorder};

    #[must_use]
    pub(crate) struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn temp(label: &str) -> TempDir {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "vapor-update-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    pub(crate) fn context(root: &Path, running: &str) -> Context {
        Context {
            layout: layout(root),
            config_dir: root.join("config"),
            receipt_dir: root.join("config"),
            state_dir: root.join("state"),
            target: "test".into(),
            running: v(running),
            method: InstallMethod::Script,
            settings: Settings::resolve(|_| None, None, InstallMethod::Script),
            plain: false,
        }
    }

    const MANIFEST_URL: &str =
        "https://github.com/vaportown/vapor/releases/download/v0.8.0/vapor-release.json";

    fn recorder(ctx: &Context, app: App, version: &'static str) -> Recorder {
        let r = Recorder::new(
            vapor_telemetry::Context {
                app,
                app_version: version,
                install_method: "script",
                os: "linux",
                os_version: "6.8".into(),
                arch: "aarch64",
                build: "local",
                channel: "stable",
            },
            Paths {
                consent: ctx.config_dir.join("telemetry.json"),
                state_dir: ctx.state_dir.join("telemetry"),
            },
            vec![],
            false,
        );
        r.mark_notice_shown().unwrap();
        r
    }

    /// A signed 0.8.0 release with one archive for target `test`.
    fn release(
        root: &Path,
        fake: &mut Fake,
        pair: &ring::signature::Ed25519KeyPair,
        version: &str,
    ) -> Manifest {
        let archive = fake_archive(root, version, "vapor-trail-0.3.1");
        let bytes = std::fs::read(&archive).unwrap();
        let name = archive.file_name().unwrap().to_str().unwrap().to_string();
        let url = format!("https://github.com/vaportown/vapor/releases/download/v{version}/{name}");
        let manifest = serde_json::to_vec(&serde_json::json!({
            "schema": 1, "product": "vapor", "version": version, "tag": format!("v{version}"),
            "channel": "stable", "publishedAt": "2026-12-09T00:00:00Z",
            "daemonProtocol": {"min": 1, "max": 1},
            "artifacts": [{"target": "test", "name": name, "url": url,
                "sha256": manifest::hex(&sha2::Sha256::digest(&bytes)), "size": bytes.len()}],
        }))
        .unwrap();
        let murl = format!(
            "https://github.com/vaportown/vapor/releases/download/v{version}/vapor-release.json"
        );
        fake.bodies
            .insert(format!("{murl}.sig"), sign(pair, &manifest));
        fake.bodies.insert(murl, manifest.clone());
        fake.bodies.insert(url, bytes);
        serde_json::from_slice(&manifest).unwrap()
    }

    #[test]
    fn checks_installs_and_rolls_back_a_signed_release_end_to_end() {
        let root = temp("e2e");
        let ctx = context(&root, "0.7.9");
        let (pair, public) = key(3);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        fake.bodies.insert(
            "https://vapor.town/api/update/check?product=vapor&version=0.7.9&channel=stable&os="
                .to_string()
                + check::platform().0
                + "&arch="
                + check::platform().1
                + "&install=script",
            format!(
                r#"{{"latest":{{"version":"0.8.0","manifestUrl":"{MANIFEST_URL}"}},"blocked":[]}}"#
            )
            .into_bytes(),
        );
        // A plain-file 0.7.9 install is in place.
        std::fs::create_dir_all(&ctx.layout.bin_dir).unwrap();
        let old = fake_archive(&root, "0.7.9", "vapor-trail-0.3.1");
        let staged = ctx.layout.stage(&v("0.7.9"), &old).unwrap();
        let staged = ctx.layout.release_dir(&staged);
        for name in ["vapor", "vapor-plugin-host", "vapor-trail-0.3.1"] {
            vapor_test_support::copy_executable(staged.join(name), ctx.layout.bin_dir.join(name));
        }
        std::fs::hard_link(
            ctx.layout.bin_dir.join("vapor"),
            ctx.layout.bin_dir.join("vapord"),
        )
        .unwrap();
        std::fs::remove_dir_all(&staged).unwrap();

        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        let checked = updater.check(Channel::Stable).unwrap();
        assert!(checked.from_endpoint);
        let Decision::Available {
            version,
            manifest_url,
            ..
        } = checked.decision
        else {
            panic!("{checked:?}")
        };
        assert_eq!(version, v("0.8.0"));
        let manifest = updater.manifest(&manifest_url).unwrap();
        let cli = recorder(&ctx, App::Cli, "0.7.9");
        let attempt = Attempt::start(Some(&cli), UpdateMethod::Manual, "0.7.9", None);
        assert_eq!(
            updater.install_manual(&manifest_url, &[], attempt).unwrap(),
            v("0.8.0")
        );
        assert_eq!(ctx.installed(), v("0.8.0"));
        assert_eq!(
            layout::reported_version(&ctx.layout.bin_dir.join("vapord")),
            Some(v("0.8.0"))
        );
        let receipt = Receipt::load(&ctx.config_dir).unwrap();
        assert_eq!(
            (receipt.version.as_str(), receipt.install_method.as_str()),
            ("0.8.0", "script")
        );
        let daemon = recorder(&ctx, App::Daemon, "0.8.0");
        daemon.update_ready(&ctx.layout.current().unwrap().name);
        let batch = cli.next_batch().unwrap();
        let body: serde_json::Value = serde_json::from_slice(&batch.body).unwrap();
        let events = body["batch"].as_array().unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0]["event"], "install_first_run");
        assert_eq!(events[1]["properties"]["result"], "started");
        assert_eq!(events[2]["event"], "update_applied");
        assert_eq!(events[3]["properties"]["result"], "ready");
        assert_eq!(events[3]["properties"]["to_version"], "0.8.0");

        // The same release again is a downgrade-or-equal and is refused.
        assert!(matches!(
            updater.install(&manifest, &[]),
            Err(UpdateError::Downgrade { .. })
        ));

        // A blocked older release is never rolled back to.
        assert!(updater.manual_rollback(&[v("0.7.9")]).is_err());
        assert_eq!(ctx.installed(), v("0.8.0"));
        let (from, to, paused) = updater.manual_rollback(&[]).unwrap();
        assert!(paused);
        assert_eq!((from, to), (v("0.8.0"), v("0.7.9")));
        assert_eq!(
            layout::reported_version(&ctx.layout.bin_dir.join("vapor")),
            Some(v("0.7.9"))
        );

        // The previous daemon reads config only once. Offer it the very same
        // signed release it installed above.
        let mut old = context(&root, "0.7.9");
        let config = old.config_dir.join("config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        old.settings = Settings::resolve(|_| None, Some(&text), old.method);
        assert_eq!(old.settings.mode, settings::Mode::Notify);
        let result = background_check(&old, &fake, &keys);
        assert_eq!(result.checked, Some(CheckOutcome::Available));
        assert_eq!(result.switched, None);
        assert_eq!(old.installed(), v("0.7.9"));
        let new = context(&root, "0.8.0");
        assert_eq!(background_check(&new, &fake, &keys).switched, None);
        let waiting = Updater {
            ctx: &new,
            fetch: &fake,
            keys: &keys,
        };
        let attempt = waiting.attempt(UpdateMethod::Auto, None);
        assert!(
            waiting
                .install_release(&manifest, &[], true, attempt)
                .is_err()
        );
        updater.install(&manifest, &[]).unwrap();
        rollback::resume(&new.layout, &new.config_dir, &new.state_dir, &new.running);
        assert!(!std::fs::read_to_string(&config).unwrap().contains("notify"));
        // The service can wait behind a manual install or a change of channel.
        let blocked = [v("0.8.0")];
        assert!(updater.switch_back(&blocked, Rollback::Automatic).is_err());
        let before = std::fs::read(&config).unwrap();
        std::fs::write(&config, "[update]\nmode = 'off'\n").unwrap();
        assert!(waiting.switch_back(&blocked, Rollback::Automatic).is_err());
        assert_eq!(new.installed(), v("0.8.0"));
        std::fs::write(&config, before).unwrap();
        // A withdrawal skips blocked releases and leaves the next fix eligible.
        assert_eq!(updater.rollback(&[v("0.8.0")]).unwrap().1, v("0.7.9"));
        let text = std::fs::read_to_string(config).unwrap();
        assert_eq!(
            Settings::resolve(|_| None, Some(&text), old.method).mode,
            settings::Mode::Auto
        );
    }

    #[test]
    fn an_older_manifest_and_a_blocked_release_are_never_installed() {
        let root = temp("refuse");
        let ctx = context(&root, "0.9.0");
        let (pair, public) = key(4);
        let mut fake = Fake::default();
        let manifest = release(&root, &mut fake, &pair, "0.8.0");
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        assert!(matches!(
            updater.install(&manifest, &[]),
            Err(UpdateError::Downgrade { .. })
        ));
        let ctx = context(&root, "0.7.0");
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        assert_eq!(
            updater.install(&manifest, &[v("0.8.0")]),
            Err(UpdateError::Blocked("0.8.0".into()))
        );
        assert!(ctx.layout.kept().is_empty());
    }

    #[test]
    fn a_tampered_archive_is_never_staged() {
        let root = temp("tampered");
        let ctx = context(&root, "0.7.0");
        let (pair, public) = key(5);
        let mut fake = Fake::default();
        let manifest = release(&root, &mut fake, &pair, "0.8.0");
        let url = manifest.artifacts[0].url.clone();
        let body = fake.bodies.get_mut(&url).unwrap();
        let last = body.len() - 1;
        body[last] ^= 0xff;
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        let cli = recorder(&ctx, App::Cli, "0.7.0");
        let attempt = Attempt::start(Some(&cli), UpdateMethod::Manual, "0.7.0", None);
        assert!(matches!(
            updater.install_manual(MANIFEST_URL, &[], attempt),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
        let batch = cli.next_batch().unwrap();
        let body: serde_json::Value = serde_json::from_slice(&batch.body).unwrap();
        let events = body["batch"].as_array().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[1]["properties"]["result"], "started");
        assert_eq!(events[2]["properties"]["result"], "failed");
        assert!(!events[2].to_string().contains(&manifest.artifacts[0].name));
        assert!(ctx.layout.kept().is_empty());
        assert!(ctx.layout.current_version().is_none());
    }

    #[test]
    fn a_missing_signature_or_key_ring_installs_nothing() {
        let root = temp("unsigned");
        let ctx = context(&root, "0.7.0");
        let (pair, public) = key(6);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        fake.bodies.remove(&format!("{MANIFEST_URL}.sig"));
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        assert_eq!(
            updater.manifest(MANIFEST_URL),
            Err(UpdateError::NoSignedManifest)
        );
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        assert_eq!(
            updater.manifest(MANIFEST_URL),
            Err(UpdateError::NotProvisioned)
        );
        assert!(matches!(
            updater.manifest("https://example.com/vapor-release.json"),
            Err(UpdateError::NotProvisioned)
        ));
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        assert!(matches!(
            updater.manifest("https://example.com/vapor-release.json"),
            Err(UpdateError::NotAllowed(_))
        ));
    }

    #[test]
    fn an_unreachable_endpoint_falls_back_to_the_latest_github_manifest() {
        let root = temp("fallback");
        let ctx = context(&root, "0.7.0");
        let (pair, public) = key(7);
        let mut fake = Fake {
            offline_prefix: Some("https://vapor.town/".into()),
            ..Fake::default()
        };
        release(&root, &mut fake, &pair, "0.8.0");
        let latest = fake.bodies[MANIFEST_URL].clone();
        fake.bodies.insert(
            format!("{}.sig", check::GITHUB_LATEST_MANIFEST),
            sign(&pair, &latest),
        );
        fake.bodies
            .insert(check::GITHUB_LATEST_MANIFEST.into(), latest);
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        let checked = updater.check(Channel::Stable).unwrap();
        assert!(!checked.from_endpoint);
        assert!(
            matches!(checked.decision, Decision::Available { ref version, .. } if version == &v("0.8.0"))
        );
        // With no key ring the fallback cannot be trusted, so the endpoint's error stands.
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[],
        };
        assert!(matches!(
            updater.check(Channel::Stable),
            Err(UpdateError::Network(_))
        ));
    }

    #[test]
    fn background_checks_keep_the_first_rollout_seed() {
        let root = temp("rollout-seed");
        let mut ctx = context(&root, "0.7.0");
        ctx.settings.mode = settings::Mode::Notify;
        let (os, arch) = check::platform();
        let mut fake = Fake::default();
        fake.bodies.insert(
            format!("https://vapor.town/api/update/check?product=vapor&version=0.7.0&channel=stable&os={os}&arch={arch}&install=script"),
            format!(r#"{{"latest":{{"version":"0.8.0","manifestUrl":"{MANIFEST_URL}"}},"rolloutPercent":0}}"#).into_bytes(),
        );
        let check = || {
            let out = background_check(&ctx, &fake, &[]);
            assert_eq!(out.checked, Some(CheckOutcome::Current));
            assert!(out.switched.is_none());
            UpdateState::load(&ctx.state_dir)
                .rollout_seed
                .expect("fresh check retained its seed")
        };
        let first = check();
        assert_eq!(first.len(), 64);
        assert_eq!(check(), first);
    }

    #[test]
    fn the_background_check_installs_in_auto_mode_and_only_records_in_notify_mode() {
        let root = temp("background");
        let (pair, public) = key(8);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        let (os, arch) = check::platform();
        fake.bodies.insert(
            format!("https://vapor.town/api/update/check?product=vapor&version=0.7.0&channel=stable&os={os}&arch={arch}&install=script"),
            format!(r#"{{"latest":{{"version":"0.8.0","manifestUrl":"{MANIFEST_URL}"}}}}"#).into_bytes(),
        );
        let keys = [public.as_str()];
        let mut ctx = context(&root, "0.7.0");
        ctx.settings.mode = settings::Mode::Notify;
        let notice = background_check(&ctx, &fake, &keys);
        assert_eq!(notice.line, None);
        assert_eq!(notice.available, Some(v("0.8.0")));
        assert_eq!(
            UpdateState::load(&ctx.state_dir).available.as_deref(),
            Some("0.8.0")
        );
        assert!(ctx.layout.kept().is_empty());
        // With no key ring, auto mode records the release and installs nothing.
        ctx.settings.mode = settings::Mode::Auto;
        assert!(
            background_check(&ctx, &fake, &[])
                .line
                .unwrap()
                .contains("not yet provisioned")
        );
        // A failure other than a plain-file install is logged every time, not once.
        assert!(background_check(&ctx, &fake, &[]).line.is_some());
        assert!(ctx.layout.kept().is_empty());
        let done = background_check(&ctx, &fake, &keys);
        assert_eq!(done.line.as_deref(), Some("installed Vapor 0.8.0"));
        assert_eq!(done.available, None);
        assert_eq!(done.checked, Some(CheckOutcome::Available));
        assert_eq!(
            done.switched,
            Some(Switch {
                from: v("0.7.0"),
                to: v("0.8.0"),
                rollback: false
            })
        );
        let state = UpdateState::load(&ctx.state_dir);
        assert_eq!(
            (state.available, state.installed.as_deref()),
            (None, Some("0.8.0"))
        );
        ctx.settings.background_disabled = true;
        let requests = fake.requests.lock().unwrap().len();
        assert_eq!(background_check(&ctx, &fake, &keys).line, None);
        assert_eq!(fake.requests.lock().unwrap().len(), requests);
    }

    // [update.signed] The person can change channels or pause installs after
    // the service fetched a signed release and before it activates that release.
    #[test]
    fn an_automatic_install_stops_when_the_person_changes_the_update_settings() {
        let root = temp("policy-change");
        let (pair, public) = key(8);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        let ctx = context(&root, "0.7.0");
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[public.as_str()],
        };
        let manifest = updater.manifest(MANIFEST_URL).unwrap();
        std::fs::create_dir_all(&ctx.config_dir).unwrap();
        for setting in ["mode = 'off'", "mode = 'notify'", "channel = 'beta'"] {
            std::fs::write(
                ctx.config_dir.join("config.toml"),
                format!("[update]\n{setting}\n"),
            )
            .unwrap();
            let attempt = updater.attempt(UpdateMethod::Auto, None);
            assert!(
                updater
                    .install_release(&manifest, &[], true, attempt)
                    .is_err(),
                "{setting}"
            );
            assert_eq!(ctx.installed(), v("0.7.0"));
        }
    }

    #[test]
    fn a_signed_beta_waits_for_consent_through_the_end_of_the_download() {
        let root = temp("channel");
        let mut ctx = context(&root, "0.7.0");
        let (pair, public) = key(8);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        let (os, arch) = check::platform();
        fake.bodies.insert(
            format!("https://vapor.town/api/update/check?product=vapor&version=0.7.0&channel=beta&os={os}&arch={arch}&install=script"),
            format!(r#"{{"latest":{{"version":"0.8.0","manifestUrl":"{MANIFEST_URL}"}}}}"#).into_bytes(),
        );
        let keys = [public.as_str()];
        std::fs::create_dir_all(&ctx.config_dir).unwrap();
        let path = ctx.config_dir.join("config.toml");
        let beta = "[update]\nchannel = 'beta'\n";
        std::fs::write(&path, beta).unwrap();
        assert!(ctx.refresh_settings().unwrap());
        let pause = path.clone();
        fake.after_download = Some(Box::new(move || {
            std::fs::write(&pause, "[update]\nmode = 'off'\n").unwrap();
        }));
        assert!(background_check(&ctx, &fake, &keys).switched.is_none());
        assert!(ctx.layout.kept().is_empty());
        assert!(ctx.refresh_settings().unwrap());
        assert_eq!(ctx.settings.mode, settings::Mode::Off);
        fake.after_download = None;
        std::fs::write(path, beta).unwrap();
        assert!(ctx.refresh_settings().unwrap());
        assert!(background_check(&ctx, &fake, &keys).switched.is_some());
        assert_eq!(ctx.installed(), v("0.8.0"));
    }

    #[test]
    fn a_running_service_follows_the_update_table_and_keeps_its_environment() {
        let root = temp("settings");
        let mut ctx = context(&root, "0.7.0");
        ctx.settings.background_disabled = true;
        let before = ctx.settings.clone();
        std::fs::create_dir_all(&ctx.config_dir).unwrap();
        let path = ctx.config_dir.join("config.toml");
        std::fs::write(&path, "[update]\nmode = 'off'").unwrap();
        assert!(ctx.refresh_settings().unwrap());
        assert_eq!(ctx.settings.mode, settings::Mode::Off);
        assert!(!ctx.refresh_settings().unwrap());
        for broken in ["[update", "[update]\nmode = 1", "[update]\nchannel = 'bad'"] {
            std::fs::write(&path, broken).unwrap();
            assert!(ctx.refresh_settings().is_err());
            assert_eq!(ctx.settings.mode, settings::Mode::Off);
        }
        std::fs::write(&path, "[update]\nmode = 'auto'\nchannel = 'beta'").unwrap();
        assert!(ctx.refresh_settings().unwrap());
        assert_eq!(ctx.settings.channel, Channel::Beta);
        assert!(!ctx.settings.background_checks());
        std::fs::remove_file(path).unwrap();
        assert!(ctx.refresh_settings().unwrap());
        assert_eq!(ctx.settings, before);
    }

    #[test]
    fn a_file_left_half_written_by_a_restart_blocks_no_write() {
        let root = temp("half-written");
        let left = root.join(format!(".update.json.{}.tmp", std::process::id()));
        std::fs::write(left, "{").unwrap();
        let path = root.join("update.json");
        for text in ["{}", "[]"] {
            write_atomic(&path, text.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_download_from_before_a_restart_leaves_the_next_one_alone() {
        use std::io::Write as _;
        let root = temp("old-download");
        let ctx = context(&root, "0.7.0");
        let (pair, public) = key(8);
        let mut fake = Fake::default();
        let manifest = release(&root, &mut fake, &pair, "0.8.0");
        // systemd lets the old curl go on, and the next release has the same process id.
        std::fs::create_dir_all(&ctx.layout.data_dir).unwrap();
        let name = format!(".download-{}.tar.gz", std::process::id());
        let old = std::fs::File::create(ctx.layout.data_dir.join(name)).unwrap();
        fake.after_download = Some(Box::new(move || (&old).write_all(b"late").unwrap()));
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &[public.as_str()],
        };
        updater.install(&manifest, &[]).unwrap();
        assert_eq!(ctx.installed(), v("0.8.0"));
    }

    #[test]
    fn an_update_waits_for_the_lock_and_then_sees_the_newer_install() {
        let root = temp("lock");
        let ctx = context(&root, "0.7.0");
        let (pair, public) = key(9);
        let mut fake = Fake::default();
        let manifest = release(&root, &mut fake, &pair, "0.8.0");
        // Another updater holds the lock and installs 0.9.0 meanwhile.
        let held = Lock::take(&ctx.layout.data_dir).unwrap();
        let newer = ctx.layout.versions_dir().join("0.9.0");
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(newer.join("vapor"), "").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn({
            let ctx = ctx.clone();
            let keys = [public.clone()];
            move || {
                let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
                let updater = Updater {
                    ctx: &ctx,
                    fetch: &fake,
                    keys: &keys,
                };
                tx.send(updater.install(&manifest, &[])).unwrap();
            }
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(100))
                .is_err()
        );
        vapor_os::update::replace_with_symlink(
            Path::new("versions/0.9.0"),
            &ctx.layout.current_link(),
        )
        .unwrap();
        drop(held);
        let outcome = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert!(
            matches!(outcome, Err(UpdateError::Downgrade { .. })),
            "{outcome:?}"
        );
        waiter.join().unwrap();
        assert_eq!(ctx.layout.current_version(), Some(v("0.9.0")));
    }

    #[test]
    fn a_plain_file_install_is_left_to_the_installer() {
        let root = temp("plain");
        let mut ctx = context(&root, "0.7.0");
        ctx.plain = true;
        let (pair, public) = key(10);
        let mut fake = Fake::default();
        let manifest = release(&root, &mut fake, &pair, "0.8.0");
        let keys = [public.as_str()];
        let updater = Updater {
            ctx: &ctx,
            fetch: &fake,
            keys: &keys,
        };
        assert!(matches!(
            updater.install(&manifest, &[]),
            Err(UpdateError::PlainLayout(_))
        ));
        assert!(matches!(
            updater.rollback(&[]),
            Err(UpdateError::PlainLayout(_))
        ));
        assert!(ctx.layout.kept().is_empty());
    }

    #[test]
    fn a_plain_file_install_logs_an_available_release_once() {
        let root = temp("plain-note");
        let (pair, public) = key(11);
        let mut fake = Fake::default();
        release(&root, &mut fake, &pair, "0.8.0");
        let (os, arch) = check::platform();
        fake.bodies.insert(
            format!("https://vapor.town/api/update/check?product=vapor&version=0.7.0&channel=stable&os={os}&arch={arch}&install=script"),
            format!(r#"{{"latest":{{"version":"0.8.0","manifestUrl":"{MANIFEST_URL}"}}}}"#).into_bytes(),
        );
        let keys = [public.as_str()];
        let mut ctx = context(&root, "0.7.0");
        ctx.plain = true;
        ctx.settings.mode = settings::Mode::Auto;
        let first = background_check(&ctx, &fake, &keys);
        assert!(first.line.unwrap().contains("was not installed"));
        assert_eq!(first.checked, Some(CheckOutcome::Available));
        assert_eq!(first.switched, None);
        assert_eq!(background_check(&ctx, &fake, &keys).line, None);
        assert!(ctx.layout.kept().is_empty());
        assert_eq!(
            UpdateState::load(&ctx.state_dir).available.as_deref(),
            Some("0.8.0")
        );
    }

    #[test]
    fn formats_rfc3339_times_and_reads_hex() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_774_400), "2026-12-09T00:00:00Z");
        assert_eq!(unhex("0aff"), Some(vec![10, 255]));
        assert_eq!(unhex("0g"), None);
    }
}
