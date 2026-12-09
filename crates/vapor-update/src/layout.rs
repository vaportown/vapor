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
//! already running keeps the files it started from.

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

fn io(e: std::io::Error) -> UpdateError {
    UpdateError::Io(e.to_string())
}

/// The names a release folder holds that get a command link: the programs, not the
/// license or notes beside them.
fn is_program(name: &str) -> bool {
    name.starts_with("vapor") && !name.starts_with('.')
}

impl Layout {
    pub fn versions_dir(&self) -> PathBuf {
        self.data_dir.join("versions")
    }

    pub fn current_link(&self) -> PathBuf {
        self.data_dir.join("current")
    }

    pub fn version_dir(&self, version: &Version) -> PathBuf {
        self.versions_dir().join(version.to_string())
    }

    /// The release `current` names, if the linked layout is in place.
    pub fn current_version(&self) -> Option<Version> {
        let target = std::fs::read_link(self.current_link()).ok()?;
        Version::parse(target.file_name()?.to_str()?)
    }

    /// Every complete release folder, oldest first.
    pub fn kept(&self) -> Vec<Version> {
        let mut out: Vec<Version> = std::fs::read_dir(self.versions_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Version::parse(e.file_name().to_str()?))
            .filter(|v| self.version_dir(v).join("vapor").is_file())
            .collect();
        out.sort();
        out
    }

    /// The newest kept release older than `than`.
    pub fn rollback_target(&self, than: &Version) -> Option<Version> {
        self.kept().into_iter().filter(|v| v < than).max()
    }

    /// Unpacks the verified `archive` of `version` into its release folder and checks
    /// that the programs are whole and report that version. A complete folder from an
    /// earlier attempt is kept as it is.
    pub fn stage(&self, version: &Version, archive: &Path) -> Result<PathBuf, UpdateError> {
        let dest = self.version_dir(version);
        if dest.join("vapor").is_file() && check_release_dir(&dest, version).is_ok() {
            return Ok(dest);
        }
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
            if dest.exists() {
                std::fs::remove_dir_all(&dest).map_err(io)?;
            }
            std::fs::rename(&unpacked, &dest).map_err(io)?;
            Ok(dest.clone())
        })();
        let _ = std::fs::remove_dir_all(&scratch);
        result
    }

    /// Makes `version` the one in use: moves a plain-file install into its own release
    /// folder first, switches `current`, then points each command link through it.
    pub fn activate(&self, version: &Version) -> Result<(), UpdateError> {
        let dir = self.version_dir(version);
        if !dir.join("vapor").is_file() {
            return Err(UpdateError::Io(format!(
                "{} is not installed",
                dir.display()
            )));
        }
        self.adopt_plain_install()?;
        vapor_os::update::replace_with_symlink(
            &Path::new("versions").join(version.to_string()),
            &self.current_link(),
        )
        .map_err(io)?;
        self.link_commands(&dir)
    }

    /// Points `bin_dir/<program>` at `current/<program>` for every program of the
    /// release in `dir`, and removes links to programs it no longer has.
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
            if std::fs::read_link(&link).ok().as_deref() == Some(target.as_path()) {
                continue;
            }
            if link.is_dir() && !link.is_symlink() {
                return Err(UpdateError::Io(format!("{} is a folder", link.display())));
            }
            vapor_os::update::replace_with_symlink(&target, &link).map_err(io)?;
        }
        // A program an older release had and this one does not (a renamed companion).
        for entry in std::fs::read_dir(&self.bin_dir).map_err(io)?.flatten() {
            let link = entry.path();
            if let Ok(target) = std::fs::read_link(&link)
                && target.parent() == Some(current.as_path())
                && !programs
                    .iter()
                    .any(|p| target.file_name() == Some(p.as_ref()))
            {
                let _ = std::fs::remove_file(&link);
            }
        }
        Ok(())
    }

    /// A plain-file install (the installer before release folders) becomes the release
    /// folder of the version it reports, so it can be rolled back to. Its files are
    /// linked, not moved: running programs and the old names are left as they are until
    /// [`Layout::activate`] replaces each name with a link.
    pub fn adopt_plain_install(&self) -> Result<Option<Version>, UpdateError> {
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
        let dest = self.version_dir(&version);
        if dest.exists() {
            return Ok(Some(version));
        }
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
        std::fs::rename(&scratch, &dest).map_err(io)?;
        Ok(Some(version))
    }

    /// Removes release folders other than `current`, the ones in `keep`, and the
    /// [`PREVIOUS_KEPT`] newest older than `current`. Returns the removed versions.
    pub fn prune(&self, keep: &[Version]) -> Vec<Version> {
        let Some(current) = self.current_version() else {
            return Vec::new();
        };
        let kept = self.kept();
        let previous: Vec<&Version> = kept
            .iter()
            .filter(|v| *v < &current)
            .rev()
            .take(PREVIOUS_KEPT)
            .collect();
        let mut removed = Vec::new();
        for v in &kept {
            if v == &current || keep.contains(v) || previous.contains(&v) {
                continue;
            }
            if std::fs::remove_dir_all(self.version_dir(v)).is_ok() {
                removed.push(v.clone());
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
        let archive = fake_archive(&root, "0.8.0", "vapor-trail-0.3.1");
        let dir = layout.stage(&v("0.8.0"), &archive).unwrap();
        assert_eq!(dir, layout.version_dir(&v("0.8.0")));
        layout.activate(&v("0.8.0")).unwrap();
        assert_eq!(layout.current_version(), Some(v("0.8.0")));
        for name in ["vapor", "vapord", "vapor-plugin-host", "vapor-trail-0.3.1"] {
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
        let archive = fake_archive(&root, "0.9.0", "vapor-trail-0.4.0");
        layout.stage(&v("0.9.0"), &archive).unwrap();
        layout.activate(&v("0.9.0")).unwrap();
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapor")),
            Some(v("0.9.0"))
        );
        assert!(layout.bin_dir.join("vapor-trail-0.4.0").exists());
        assert!(std::fs::symlink_metadata(layout.bin_dir.join("vapor-trail-0.3.1")).is_err());
        assert_eq!(layout.rollback_target(&v("0.9.0")), Some(v("0.8.0")));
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
        layout.stage(&v("0.8.0"), &archive).unwrap();
        layout.activate(&v("0.8.0")).unwrap();

        assert_eq!(layout.kept(), vec![v("0.7.9"), v("0.8.0")]);
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapord")),
            Some(v("0.8.0"))
        );
        assert_eq!(
            reported_version(&layout.version_dir(&v("0.7.9")).join("vapord")),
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
        assert_eq!(layout.rollback_target(&v("0.8.0")), Some(v("0.7.9")));
        layout.activate(&v("0.7.9")).unwrap();
        assert_eq!(
            reported_version(&layout.bin_dir.join("vapor")),
            Some(v("0.7.9"))
        );
    }

    #[test]
    fn pruning_keeps_current_the_running_release_and_two_previous() {
        let root = temp("prune");
        let layout = layout(&root);
        for version in ["0.5.0", "0.6.0", "0.7.0", "0.7.5", "0.8.0", "0.9.0"] {
            let dir = layout.version_dir(&v(version));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("vapor"), "").unwrap();
        }
        vapor_os::update::replace_with_symlink(Path::new("versions/0.8.0"), &layout.current_link())
            .unwrap();
        // 0.9.0 is newer than current: a release rolled back from, not kept.
        let removed = layout.prune(&[v("0.5.0")]);
        assert_eq!(removed, vec![v("0.6.0"), v("0.9.0")]);
        assert_eq!(
            layout.kept(),
            vec![v("0.5.0"), v("0.7.0"), v("0.7.5"), v("0.8.0")]
        );
    }

    #[test]
    fn readers_always_find_current_while_it_is_swapped() {
        let root = temp("atomic");
        let layout = layout(&root);
        for version in ["1.0.0", "1.0.1"] {
            std::fs::create_dir_all(layout.version_dir(&v(version))).unwrap();
        }
        let link = layout.current_link();
        vapor_os::update::replace_with_symlink(Path::new("versions/1.0.0"), &link).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (link, stop) = (link.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut reads = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) || reads == 0 {
                    let target = std::fs::read_link(&link).expect("current was missing mid-swap");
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
