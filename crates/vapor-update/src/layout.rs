// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The installer's folders. Each release lives in its own folder, `current` names the
//! one in use, and the commands in the install folder are links through `current`:
//!
//! ```text
//! ~/.local/share/vapor/versions/0.8.0/{vapor, vapord, vapor-plugin-host, vapor-trail-...}
//! ~/.local/share/vapor/current -> versions/0.8.0
//! ~/.local/bin/vapor           -> ~/.local/share/vapor/current/vapor
//! ```
//!
//! Switching releases renames one new `current` link over the old one, so every command
//! changes together and a reader never sees a missing or half-written program. A process
//! already running keeps the files it started from. A folder is never changed once made:
//! installing a version again makes a new folder (`0.8.0+u<time>p<pid>`) and switches to
//! it. Every change here happens under the data folder's `.update.lock`, which
//! `scripts/install.sh` takes too.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::UpdateError;
use crate::version::Version;

/// Kept besides the current release and any that are running.
pub const PREVIOUS_KEPT: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// `~/.local/share/vapor`.
    pub data_dir: PathBuf,
    /// Where the commands are: `~/.local/bin`, or `VAPOR_INSTALL_DIR`.
    pub bin_dir: PathBuf,
}

/// One release folder: the version it holds and the folder's name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release {
    pub version: Version,
    pub name: String,
}

impl Release {
    fn from_name(name: &str) -> Option<Self> {
        if name.starts_with('.') {
            return None;
        }
        Some(Self {
            version: Version::parse(name)?,
            name: name.to_string(),
        })
    }
}

fn io(e: std::io::Error) -> UpdateError {
    UpdateError::Io(e.to_string())
}

/// The programs a release folder holds that get a command link. Nothing else in the
/// install folder, such as `vapor-browser`, is ever linked, moved, or removed.
pub fn is_program(name: &str) -> bool {
    matches!(name, "vapor" | "vapord" | "vapor-plugin-host")
        || name
            .strip_prefix("vapor-trail")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// The prefix of the marker a running program leaves in its release folder.
const RUNNING_MARKER: &str = ".running.";

impl Layout {
    pub fn versions_dir(&self) -> PathBuf {
        self.data_dir.join("versions")
    }

    pub fn current_link(&self) -> PathBuf {
        self.data_dir.join("current")
    }

    pub fn release_dir(&self, release: &Release) -> PathBuf {
        self.versions_dir().join(&release.name)
    }

    /// The release `current` names, if the linked layout is in place.
    pub fn current(&self) -> Option<Release> {
        let target = std::fs::read_link(self.current_link()).ok()?;
        Release::from_name(target.file_name()?.to_str()?)
    }

    pub fn current_version(&self) -> Option<Version> {
        self.current().map(|r| r.version)
    }

    /// Every complete release folder, oldest first.
    pub fn kept(&self) -> Vec<Release> {
        let mut out: Vec<Release> = std::fs::read_dir(self.versions_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Release::from_name(e.file_name().to_str()?))
            .filter(|r| self.release_dir(r).join("vapor").is_file())
            .collect();
        out.sort();
        out
    }

    /// The newest kept release older than `than` and not in `blocked`.
    pub fn rollback_target(&self, than: &Version, blocked: &[Version]) -> Option<Release> {
        self.kept()
            .into_iter()
            .filter(|r| &r.version < than && !blocked.contains(&r.version))
            .max()
    }

    /// A folder name for `version` that no folder has: the version itself, or the
    /// version with a build suffix when a folder of that version exists.
    fn fresh_name(&self, version: &Version) -> String {
        let plain = version.to_string();
        if !self.versions_dir().join(&plain).exists() {
            return plain;
        }
        let base = format!("{plain}+u{}p{}", crate::now_secs(), std::process::id());
        let mut name = base.clone();
        let mut n = 1;
        while self.versions_dir().join(&name).exists() {
            name = format!("{base}.{n}");
            n += 1;
        }
        name
    }

    /// Unpacks the verified `archive` of `version` into a new release folder and checks
    /// that the programs are whole and report that version. An existing folder is never
    /// reused or changed.
    pub fn stage(&self, version: &Version, archive: &Path) -> Result<Release, UpdateError> {
        let versions = self.versions_dir();
        std::fs::create_dir_all(&versions).map_err(io)?;
        let scratch = versions.join(format!(".stage-{version}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir(&scratch).map_err(io)?;
        let result = (|| {
            let status = Command::new("tar")
                .arg("-xzf")
                .arg(archive)
                .arg("-C")
                .arg(&scratch)
                .status()
                .map_err(|e| UpdateError::Io(format!("could not run tar: {e}")))?;
            if !status.success() {
                return Err(UpdateError::Io(format!(
                    "tar could not unpack the archive ({status})"
                )));
            }
            let mut tops = std::fs::read_dir(&scratch).map_err(io)?.flatten();
            let (Some(top), None) = (tops.next(), tops.next()) else {
                return Err(UpdateError::Malformed(
                    "archive must hold one folder".into(),
                ));
            };
            let unpacked = top.path();
            check_release_dir(&unpacked, version)?;
            let release = Release {
                version: version.clone(),
                name: self.fresh_name(version),
            };
            std::fs::rename(&unpacked, self.release_dir(&release)).map_err(io)?;
            Ok(release)
        })();
        let _ = std::fs::remove_dir_all(&scratch);
        result
    }

    /// Makes `release` the one in use: moves a plain-file install into its own release
    /// folder first, switches `current`, then points each command link through it.
    pub fn activate(&self, release: &Release) -> Result<(), UpdateError> {
        let dir = self.release_dir(release);
        if !dir.join("vapor").is_file() {
            return Err(UpdateError::Io(format!(
                "{} is not installed",
                dir.display()
            )));
        }
        self.adopt_plain_install()?;
        vapor_os::update::replace_with_symlink(
            &Path::new("versions").join(&release.name),
            &self.current_link(),
        )
        .map_err(io)?;
        self.link_commands(&dir)
    }

    /// Points `bin_dir/<program>` at `current/<program>` for every program of the
    /// release in `dir`, and removes links to programs it no longer has. A link that is
    /// right already is made again: macOS goes by the date of the link, not by what it leads
    /// to, to see that a service has another program to start.
    fn link_commands(&self, dir: &Path) -> Result<(), UpdateError> {
        std::fs::create_dir_all(&self.bin_dir).map_err(io)?;
        let current = self.current_link();
        let mut programs = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(io)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| is_program(n)) else {
                continue;
            };
            programs.push(name.to_string());
            let link = self.bin_dir.join(name);
            let target = current.join(name);
            if link.is_dir() && !link.is_symlink() {
                return Err(UpdateError::Io(format!("{} is a folder", link.display())));
            }
            let right = std::fs::read_link(&link).is_ok_and(|now| now == target);
            let made = vapor_os::update::replace_with_symlink(&target, &link);
            if !right {
                made.map_err(io)?;
            }
        }
        // A program an older release had and this one does not (a renamed companion).
        for entry in std::fs::read_dir(&self.bin_dir).map_err(io)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| is_program(n)) else {
                continue;
            };
            let link = entry.path();
            if let Ok(target) = std::fs::read_link(&link)
                && target == current.join(name)
                && !programs.iter().any(|p| p == name)
            {
                let _ = std::fs::remove_file(&link);
            }
        }
        Ok(())
    }

    /// A plain-file install (the installer before release folders) becomes a release
    /// folder of the version it reports, so it can be rolled back to. Its files are
    /// linked, not moved: running programs and the old names are left as they are until
    /// [`Layout::activate`] replaces each name with a link.
    pub fn adopt_plain_install(&self) -> Result<Option<Release>, UpdateError> {
        let cli = self.bin_dir.join("vapor");
        let Ok(meta) = std::fs::symlink_metadata(&cli) else {
            return Ok(None);
        };
        if !meta.is_file() {
            return Ok(None);
        }
        let Some(version) = reported_version(&cli) else {
            return Ok(None);
        };
        std::fs::create_dir_all(self.versions_dir()).map_err(io)?;
        let scratch = self
            .versions_dir()
            .join(format!(".adopt-{version}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir(&scratch).map_err(io)?;
        for entry in std::fs::read_dir(&self.bin_dir).map_err(io)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| is_program(n)) else {
                continue;
            };
            let path = entry.path();
            if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let copy = scratch.join(name);
            if std::fs::hard_link(&path, &copy).is_err() {
                std::fs::copy(&path, &copy).map_err(io)?;
            }
        }
        let release = Release {
            name: self.fresh_name(&version),
            version,
        };
        std::fs::rename(&scratch, self.release_dir(&release)).map_err(io)?;
        Ok(Some(release))
    }

    /// Leaves a marker naming this process in the release folder `program` runs from,
    /// so [`Layout::prune`] keeps that folder while the process lives. Returns the
    /// marker, which the process removes when it exits; `None` when `program` is not in
    /// a release folder.
    pub fn mark_running(&self, program: &Path, version: &str) -> Option<PathBuf> {
        let program = vapor_os::update::release_program(&self.versions_dir(), program)?;
        let folder = program.parent()?;
        let marker = folder.join(format!("{RUNNING_MARKER}{}", std::process::id()));
        std::fs::write(&marker, version).ok()?;
        Some(marker)
    }

    /// Whether a live process left a marker in `dir`. Markers of ended processes are
    /// removed.
    fn in_use(dir: &Path) -> bool {
        let mut used = false;
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|n| n.strip_prefix(RUNNING_MARKER))
                .and_then(|p| p.parse::<u32>().ok())
            else {
                continue;
            };
            if vapor_os::process::is_alive(pid) == Some(false) {
                let _ = std::fs::remove_file(entry.path());
            } else {
                used = true;
            }
        }
        used
    }

    /// Removes release folders no longer needed and returns them. Kept: the one
    /// `current` names, every folder of a version in `keep` (the versions running now),
    /// every folder a running program marked, every release newer than `current` (one
    /// rolled back from, or one an installer made and has yet to switch to), and the
    /// [`PREVIOUS_KEPT`] newest versions older than `current`. Without a `current`
    /// nothing is removed. Call it holding the update lock.
    pub fn prune(&self, keep: &[Version]) -> Vec<Release> {
        let Some(current) = self.current() else {
            return Vec::new();
        };
        let kept = self.kept();
        let mut previous: Vec<&Version> = kept
            .iter()
            .map(|r| &r.version)
            .filter(|v| *v < &current.version)
            .collect();
        previous.dedup();
        let previous: Vec<&Version> = previous.into_iter().rev().take(PREVIOUS_KEPT).collect();
        let mut removed = Vec::new();
        for release in &kept {
            if release == &current
                || release.version > current.version
                || keep.contains(&release.version)
                || previous.contains(&&release.version)
                || Self::in_use(&self.release_dir(release))
            {
                continue;
            }
            // An older folder of the current version, or an old release: renamed aside
            // first, so no reader finds it half removed.
            let dir = self.release_dir(release);
            let aside = self.versions_dir().join(format!(
                ".remove-{}-{}",
                release.name,
                std::process::id()
            ));
            if std::fs::rename(&dir, &aside).is_ok() {
                let _ = std::fs::remove_dir_all(&aside);
                removed.push(release.clone());
            }
        }
        removed
    }
}

/// The version `<program> --version` prints (`vapor 0.8.0`), if it runs.
pub fn reported_version(program: &Path) -> Option<Version> {
    let out = Command::new(program)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Version::parse(text.split_whitespace().nth(1)?)
}

/// A release folder is whole: `vapor` and `vapord` are one program, the plugin host is
/// its own, and the program runs here and reports `version`.
fn check_release_dir(dir: &Path, version: &Version) -> Result<(), UpdateError> {
    let regular = |name: &str| {
        std::fs::symlink_metadata(dir.join(name))
            .map(|m| m.is_file())
            .unwrap_or(false)
    };
    if !regular("vapor") || !regular("vapord") || !regular("vapor-plugin-host") {
        return Err(UpdateError::Malformed(
            "release archive is missing vapor, vapord, or vapor-plugin-host".into(),
        ));
    }
    match reported_version(&dir.join("vapor")) {
        Some(found) if &found == version => Ok(()),
        Some(found) => Err(UpdateError::Malformed(format!(
            "the release program reports {found}, not {version}"
        ))),
        None => Err(UpdateError::Malformed(
            "the release program does not run on this system".into(),
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tests::temp;

    pub(crate) fn v(raw: &str) -> Version {
        Version::parse(raw).unwrap()
    }

    /// A release archive whose programs are shell scripts reporting `version`.
    pub(crate) fn fake_archive(root: &Path, version: &str, trail: &str) -> PathBuf {
        let top = format!("vapor-v{version}-test");
        let src = root.join(format!("src-{version}"));
        let dir = src.join(&top);
        std::fs::create_dir_all(&dir).unwrap();
        let script = format!("#!/bin/sh\necho \"${{0##*/}} {version}\"\n");
        for name in ["vapor", "vapor-plugin-host", trail] {
            vapor_test_support::write_executable(dir.join(name), &script, 0o755);
        }
        std::fs::hard_link(dir.join("vapor"), dir.join("vapord")).unwrap();
        std::fs::write(dir.join("LICENSE"), "license").unwrap();
        let archive = root.join(format!("{top}.tar.gz"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg(&top)
            .status()
            .unwrap();
        assert!(status.success());
        archive
    }

    pub(crate) fn layout(root: &Path) -> Layout {
        Layout {
            data_dir: root.join("share/vapor"),
            bin_dir: root.join("bin"),
        }
    }

    #[test]
    fn staging_and_activating_links_every_command_through_current() {
        let root = temp("activate");
        let layout = layout(&root);
        let archive = fake_archive(&root, "0.8.0", "vapor-trail-0.6.4");
        let first = layout.stage(&v("0.8.0"), &archive).unwrap();
        assert_eq!(first.name, "0.8.0");
        layout.activate(&first).unwrap();
        assert_eq!(layout.current_version(), Some(v("0.8.0")));
        for name in ["vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.6.4"] {
            let link = layout.bin_dir.join(name);
            assert_eq!(
                std::fs::read_link(&link).unwrap(),
                layout.current_link().join(name)
            );
        }
        assert!(!layout.bin_dir.join("LICENSE").exists());
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapord")),
            Some(v("0.8.0"))
        );

        // The next release renames its companion: the old link goes, the new one comes.
        std::fs::write(layout.bin_dir.join("vapor-browser"), "another program").unwrap();
        let archive = fake_archive(&root, "0.9.0", "vapor-trail-0.6.6");
        let second = layout.stage(&v("0.9.0"), &archive).unwrap();
        layout.activate(&second).unwrap();
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapor")),
            Some(v("0.9.0"))
        );
        assert!(layout.bin_dir.join("vapor-trail-0.6.6").exists());
        assert!(std::fs::symlink_metadata(layout.bin_dir.join("vapor-trail-0.6.4")).is_err());
        assert_eq!(
            std::fs::read_to_string(layout.bin_dir.join("vapor-browser")).unwrap(),
            "another program"
        );
        assert_eq!(
            layout.rollback_target(&v("0.9.0"), &[]),
            Some(first.clone())
        );
        assert_eq!(layout.rollback_target(&v("0.9.0"), &[v("0.8.0")]), None);

        // The same version again goes in a folder of its own; the one in use is untouched.
        let held = std::fs::File::open(layout.release_dir(&second).join("vapord")).unwrap();
        let again = layout.stage(&v("0.9.0"), &archive).unwrap();
        assert_ne!(again.name, second.name);
        assert!(again.name.starts_with("0.9.0+"));
        assert_eq!(layout.current(), Some(second.clone()));
        layout.activate(&again).unwrap();
        assert_eq!(layout.current(), Some(again));
        assert!(layout.release_dir(&second).join("vapord").is_file());
        drop(held);
    }

    // [screen.restart]
    /// A Mac starts the next release of a service without a complaint once the date of the
    /// link that the service names has changed.
    #[test]
    fn every_switch_gives_the_command_links_a_new_date() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("links-again");
        let layout = layout(&root);
        let switch = |version: &str| {
            let archive = fake_archive(&root, version, "vapor-trail-0.6.6");
            let release = layout.stage(&v(version), &archive).unwrap();
            layout.activate(&release).unwrap();
            let link = layout.bin_dir.join("vapord").symlink_metadata().unwrap();
            assert!(link.is_symlink());
            link.modified().unwrap()
        };
        let first = switch("0.8.0");
        let second = switch("0.9.0");
        assert!(first < second);

        // A link in a folder that nobody may write to leads to the next release, too.
        let allow = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&layout.bin_dir, mode).unwrap();
        };
        allow(0o555);
        switch("0.9.1");
        allow(0o755);
        assert_eq!(layout.current_version(), Some(v("0.9.1")));
    }

    #[test]
    fn only_vapor_programs_are_commands() {
        for name in [
            "vapor",
            "vapord",
            "vapor-plugin-host",
            "vapor-trail",
            "vapor-trail-0.3.1",
            "vapor-trail-0.3.1.pyz",
        ] {
            assert!(is_program(name), "{name}");
        }
        for name in [
            "vapor-browser",
            "vapor-mac",
            "vaporizer",
            ".vapor",
            "vapor-trailer",
            "LICENSE",
        ] {
            assert!(!is_program(name), "{name}");
        }
    }

    #[test]
    fn an_existing_folder_of_the_version_is_never_trusted() {
        let root = temp("untrusted");
        let layout = layout(&root);
        // A folder planted under the version's name, with programs that report it.
        let planted = layout.versions_dir().join("0.8.0");
        std::fs::create_dir_all(&planted).unwrap();
        let script = "#!/bin/sh\necho \"${0##*/} 0.8.0\" planted\n";
        for name in ["vapor", "vapord", "vapor-plugin-host"] {
            vapor_test_support::write_executable(planted.join(name), script, 0o755);
        }
        let archive = fake_archive(&root, "0.8.0", "vapor-trail-0.3.1");
        let staged = layout.stage(&v("0.8.0"), &archive).unwrap();
        assert_ne!(staged.name, "0.8.0");
        let unpacked = std::fs::read_to_string(layout.release_dir(&staged).join("vapor")).unwrap();
        assert!(!unpacked.contains("planted"));
    }

    #[test]
    fn an_archive_reporting_another_version_is_not_staged() {
        let root = temp("wrong-version");
        let layout = layout(&root);
        let archive = fake_archive(&root, "0.8.0", "vapor-trail-0.3.1");
        assert!(matches!(
            layout.stage(&v("0.8.1"), &archive),
            Err(UpdateError::Malformed(_))
        ));
        assert!(layout.kept().is_empty());
        let leftovers: Vec<_> = std::fs::read_dir(layout.versions_dir()).unwrap().collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn a_plain_file_install_is_adopted_and_its_running_file_is_kept() {
        let root = temp("adopt");
        let layout = layout(&root);
        std::fs::create_dir_all(&layout.bin_dir).unwrap();
        let script = "#!/bin/sh\necho \"${0##*/} 0.7.9\"\n";
        for name in ["vapor", "vapor-plugin-host", "vapor-trail-0.3.1"] {
            vapor_test_support::write_executable(layout.bin_dir.join(name), script, 0o755);
        }
        std::fs::hard_link(layout.bin_dir.join("vapor"), layout.bin_dir.join("vapord")).unwrap();
        std::fs::write(layout.bin_dir.join("unrelated"), "keep").unwrap();
        // A process holding the old program open keeps reading the old bytes.
        let held = std::fs::File::open(layout.bin_dir.join("vapord")).unwrap();

        let archive = fake_archive(&root, "0.8.0", "vapor-trail-0.3.1");
        let staged = layout.stage(&v("0.8.0"), &archive).unwrap();
        layout.activate(&staged).unwrap();

        let kept: Vec<Version> = layout.kept().into_iter().map(|r| r.version).collect();
        assert_eq!(kept, vec![v("0.7.9"), v("0.8.0")]);
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapord")),
            Some(v("0.8.0"))
        );
        assert_eq!(
            reported_version(&layout.versions_dir().join("0.7.9").join("vapord")),
            Some(v("0.7.9"))
        );
        let mut old = String::new();
        std::io::Read::read_to_string(&mut &held, &mut old).unwrap();
        assert!(old.contains("0.7.9"));
        assert_eq!(
            std::fs::read_to_string(layout.bin_dir.join("unrelated")).unwrap(),
            "keep"
        );
        // Rolling back goes to the adopted release.
        let back = layout.rollback_target(&v("0.8.0"), &[]).unwrap();
        assert_eq!(back.version, v("0.7.9"));
        layout.activate(&back).unwrap();
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapor")),
            Some(v("0.7.9"))
        );
    }

    #[test]
    fn pruning_keeps_current_newer_running_and_two_previous_releases() {
        let root = temp("prune");
        let layout = layout(&root);
        let names = [
            "0.4.0",
            "0.5.0",
            "0.6.1",
            "0.7.0",
            "0.7.5",
            "0.8.0",
            "0.8.0+u1p1",
            "0.9.0",
            "1.0.0",
        ];
        for name in names {
            let dir = layout.versions_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("vapor"), "").unwrap();
        }
        // A running vapord marked 0.4.0; a marker of an ended process does not count.
        std::fs::write(
            layout
                .versions_dir()
                .join("0.4.0")
                .join(format!("{RUNNING_MARKER}{}", std::process::id())),
            "0.4.0",
        )
        .unwrap();
        let dead = layout
            .versions_dir()
            .join("0.6.1")
            .join(format!("{RUNNING_MARKER}4000000000"));
        std::fs::write(&dead, "0.6.1").unwrap();
        vapor_os::update::replace_with_symlink(
            Path::new("versions/0.8.0+u1p1"),
            &layout.current_link(),
        )
        .unwrap();
        let removed: Vec<String> = layout
            .prune(&[v("0.5.0")])
            .into_iter()
            .map(|r| r.name)
            .collect();
        // Newer releases (0.9.0, 1.0.0) are kept: one rolled back from or not yet switched to.
        assert_eq!(removed, vec!["0.6.1", "0.8.0"]);
        let kept: Vec<String> = layout.kept().into_iter().map(|r| r.name).collect();
        assert_eq!(
            kept,
            vec![
                "0.4.0",
                "0.5.0",
                "0.7.0",
                "0.7.5",
                "0.8.0+u1p1",
                "0.9.0",
                "1.0.0"
            ]
        );
        assert!(
            !layout
                .versions_dir()
                .read_dir()
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with('.'))
        );
    }

    #[test]
    fn a_running_daemon_marks_its_release_folder() {
        let root = temp("mark");
        let layout = layout(&root);
        let dir = layout.versions_dir().join("0.8.0");
        std::fs::create_dir_all(&dir).unwrap();
        vapor_test_support::write_executable(dir.join("vapord"), "#!/bin/sh\n", 0o755);
        let marker = layout.mark_running(&dir.join("vapord"), "0.8.0").unwrap();
        assert!(Layout::in_use(&dir));
        std::fs::remove_file(marker).unwrap();
        assert!(!Layout::in_use(&dir));
        let elsewhere = root.join("vapord");
        vapor_test_support::write_executable(&elsewhere, "#!/bin/sh\n", 0o755);
        assert_eq!(layout.mark_running(&elsewhere, "0.8.0"), None);
    }

    #[test]
    fn readers_always_find_current_while_it_is_swapped() {
        let root = temp("atomic");
        let layout = layout(&root);
        for version in ["1.0.0", "1.0.1"] {
            std::fs::create_dir_all(layout.versions_dir().join(version)).unwrap();
        }
        let link = layout.current_link();
        vapor_os::update::replace_with_symlink(Path::new("versions/1.0.0"), &link).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (link, stop) = (link.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut reads = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) || reads == 0 {
                    let target = match std::fs::read_link(&link) {
                        Ok(target) => target,
                        // APFS can answer a readlink racing a rename with EINVAL; the
                        // next read finds one link or the other. Missing is never right.
                        Err(e)
                            if std::env::consts::OS == "macos"
                                && e.kind() == std::io::ErrorKind::InvalidInput =>
                        {
                            continue;
                        }
                        Err(e) => panic!("current was missing mid-swap: {e}"),
                    };
                    assert!(target.ends_with("1.0.0") || target.ends_with("1.0.1"));
                    reads += 1;
                }
                reads
            })
        };
        for i in 0..300 {
            let next = if i % 2 == 0 {
                "versions/1.0.1"
            } else {
                "versions/1.0.0"
            };
            vapor_os::update::replace_with_symlink(Path::new(next), &link).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(reader.join().unwrap() > 0);
    }
}
