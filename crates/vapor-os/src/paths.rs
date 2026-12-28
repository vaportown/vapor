// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The folders Vapor keeps its files in.
//!
//! On macOS and Linux these are the folders Vapor has always used under the home folder:
//! `~/.config/vapor`, `~/.local/share/vapor`, and `~/.local/state/vapor`. The daemon's
//! socket lives in the state folder, so the runtime folder is the state folder. On Linux an `XDG_*_HOME` variable that names an absolute folder is
//! honoured, but only where the folder Vapor has always used does not exist yet: a host
//! that already has its files never moves them. On Windows the folders are
//! `%APPDATA%\Vapor` for configuration and `%LOCALAPPDATA%\Vapor` for the rest.
//!
//! [`Folders::resolve`] reads nothing from the machine itself: the caller passes in the
//! environment and the existence check, so tests never touch a real home folder.
//! [`Folders::current`] passes in this process's environment and file system, once: the
//! XDG choice is made the first time and kept for the life of the process, so creating
//! an old folder later never moves Vapor's files between calls.
//!
//! A `HOME` that is missing, empty, or relative gives no folders at all (`None`), where
//! code that joins paths to `HOME` itself would use it as it is. Callers moving to this
//! module take on that difference.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Identify both the canonical directory and its Git metadata. A linked
/// worktree, a symlink, or a platform without file identities has no match.
pub fn checkout_identity(folder: &Path) -> Option<String> {
    use crate::private_file::directory_identity;
    if !folder.is_absolute() || folder.canonicalize().ok()? != folder {
        return None;
    }
    let (dev, ino) = directory_identity(&folder.symlink_metadata().ok()?)?;
    let (git_dev, git_ino) = directory_identity(&folder.join(".git").symlink_metadata().ok()?)?;
    Some(format!("{dev:x}-{ino:x}-{git_dev:x}-{git_ino:x}"))
}

/// The Mac app's private command directory, only for programs shipped inside it.
pub fn app_helpers(program: &Path) -> Option<&Path> {
    let helpers = program.parent()?;
    let bundle = helpers.parent()?.parent()?;
    (helpers.ends_with("Contents/Helpers") && bundle.extension().is_some_and(|s| s == "app"))
        .then_some(helpers)
}

/// The platform whose folder layout applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Windows,
    /// A platform Vapor has no folder layout for: every folder is unknown.
    Other,
}

impl Platform {
    /// The platform this program was built for.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// Vapor's folders on one host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folders {
    pub data: PathBuf,
    pub state: PathBuf,
    pub runtime: PathBuf,
    pub config: PathBuf,
}

/// One kind of folder, with its place under the home folder and its XDG variable.
struct Kind {
    under_home: &'static str,
    xdg: &'static str,
}

const CONFIG: Kind = Kind {
    under_home: ".config",
    xdg: "XDG_CONFIG_HOME",
};
const DATA: Kind = Kind {
    under_home: ".local/share",
    xdg: "XDG_DATA_HOME",
};
const STATE: Kind = Kind {
    under_home: ".local/state",
    xdg: "XDG_STATE_HOME",
};

impl Folders {
    /// Vapor's folders for `platform`, from the variables `var` returns and the folders
    /// `exists` reports. `None` when a variable the layout needs is missing, empty, or not
    /// an absolute path: Vapor never guesses where a person's files are.
    pub fn resolve(
        platform: Platform,
        var: impl Fn(&str) -> Option<OsString>,
        exists: impl Fn(&Path) -> bool,
    ) -> Option<Self> {
        let absolute = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
        match platform {
            Platform::MacOs | Platform::Linux => {
                let home = absolute("HOME")?;
                let folder = |kind: &Kind| {
                    let old = home.join(kind.under_home).join("vapor");
                    match absolute(kind.xdg) {
                        Some(base) if platform == Platform::Linux && !exists(&old) => {
                            base.join("vapor")
                        }
                        _ => old,
                    }
                };
                let state = folder(&STATE);
                Some(Self {
                    config: folder(&CONFIG),
                    data: folder(&DATA),
                    runtime: state.clone(),
                    state,
                })
            }
            Platform::Windows => {
                let roaming = absolute("APPDATA")?.join("Vapor");
                let local = absolute("LOCALAPPDATA")?.join("Vapor");
                Some(Self {
                    config: roaming,
                    data: local.clone(),
                    state: local.clone(),
                    runtime: local,
                })
            }
            Platform::Other => None,
        }
    }

    /// Vapor's folders for this process's platform, environment, and file system, as
    /// resolved the first time any caller asked.
    pub fn current() -> Option<Self> {
        static CURRENT: OnceLock<Option<Folders>> = OnceLock::new();
        once(&CURRENT, || {
            Self::resolve(
                Platform::current(),
                |name| std::env::var_os(name),
                Path::exists,
            )
        })
    }
}

/// Home used by the local client to find the installation identity and its history.
pub fn local_client_home() -> Option<PathBuf> {
    client_home(Platform::current(), |key| std::env::var_os(key))
}

fn client_home(platform: Platform, var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let home = var("HOME");
    if platform != Platform::Windows {
        return home.map(PathBuf::from);
    }
    // Match vapord's installation identity even when both variables exist.
    // Never retry a different profile after an invalid HOME or a missing file.
    home.or_else(|| var("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The home folder of the user this process runs as, from the account database
/// (`getpwuid_r` for the real user id), never from `HOME`. `None` where it cannot be
/// learned or is not an absolute path, and on platforms with no such database here.
pub fn account_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::ffi::{CStr, OsStr};
        use std::os::unix::ffi::OsStrExt;
        let mut buffer = vec![0 as libc::c_char; 16 * 1024];
        // SAFETY: passwd is plain data; zeroes are a valid value for every field.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to live memory of the size passed, and getpwuid_r
        // writes the entry's strings into `buffer`, which outlives their use here.
        let status = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        if status != 0 || found.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        // SAFETY: pw_dir points to a NUL-terminated string inside `buffer`.
        let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
        Some(PathBuf::from(OsStr::from_bytes(dir.to_bytes()))).filter(|p| p.is_absolute())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The value in `cell`, resolving it the first time.
fn once(
    cell: &OnceLock<Option<Folders>>,
    resolve: impl FnOnce() -> Option<Folders>,
) -> Option<Folders> {
    cell.get_or_init(resolve).clone()
}

/// The updater and personal defaults share one file. Other settings and
/// install receipts keep their own locations, even after a new folder appears.
pub fn settings_dir() -> Option<PathBuf> {
    let base = config_dir()?;
    Some(choose_settings(
        &base,
        Platform::current(),
        std::env::var_os("XDG_CONFIG_HOME"),
        |path| {
            // An inaccessible file or broken link is not a request to read a different file.
            !path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        },
    ))
}

fn choose_settings(
    base: &Path,
    platform: Platform,
    xdg: Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    if platform == Platform::Linux
        && let Some(root) = xdg.map(PathBuf::from).filter(|p| p.is_absolute())
        && root.join("vapor") != base
        && !exists(&base.join("config.toml"))
        && exists(&root.join("vapor/config.toml"))
    {
        return root.join("vapor");
    }
    base.to_owned()
}

/// Where Vapor keeps its configuration, or `None` when that cannot be known.
pub fn config_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.config)
}

/// Only a missing entry rules out a repository. A broken link or an unreadable
/// directory must never give a worker permission to use the original folder.
pub fn dot_git(folder: &Path) -> std::io::Result<Option<PathBuf>> {
    for at in folder.canonicalize()?.ancestors() {
        let dot = at.join(".git");
        match dot.symlink_metadata() {
            Ok(_) => return Ok(Some(dot)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// The folder that every worktree of a repository shares, such as `/src/app/.git`. It costs a
/// few looks at the disk, so the program may ask at every check.
pub fn repository(folder: &Path) -> Option<PathBuf> {
    let dot = dot_git(folder).ok()??;
    if dot.is_dir() {
        return dot.canonicalize().ok();
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let own = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    let own = dot.parent()?.join(own);
    let shared = match std::fs::read_to_string(own.join("commondir")) {
        Ok(shared) => own.join(shared.trim()),
        // A submodule has a repository of its own.
        Err(_) => own,
    };
    shared.canonicalize().ok()
}

/// Default database path relative to `$HOME`: `~/.local/share/vapor/vapor.db`.
#[must_use]
pub fn default_vapor_db_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".local")
        .join("share")
        .join("vapor")
        .join("vapor.db")
}

/// Where Vapor keeps data a person would back up.
pub fn data_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.data)
}

/// Where Vapor keeps its own state (pool, sessions, logs).
pub fn state_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.state)
}

/// Where the daemon's socket lives.
pub fn runtime_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.runtime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OsString::from(v)))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn nothing_exists(_: &Path) -> bool {
        false
    }

    #[test]
    fn linked_worktrees_share_one_repository_even_with_relative_metadata() {
        let root = tempfile::tempdir().unwrap();
        let main = root.path().join("main");
        let peer = root.path().join("peer");
        let common = main.join(".git");
        let own = common.join("worktrees/peer");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(peer.join("src")).unwrap();
        std::fs::write(peer.join(".git"), "gitdir: ../main/.git/worktrees/peer\n").unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        let expected = Some(common.canonicalize().unwrap());
        assert_eq!(repository(&main), expected);
        assert_eq!(repository(&peer.join("src")), expected);
        let other = root.path().join("other/main");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(repository(&other), None);
        std::fs::create_dir(other.join(".git")).unwrap();
        assert_ne!(repository(&other), expected);
    }

    #[test]
    fn local_client_uses_one_profile_for_the_host_and_history() {
        let root = std::env::current_dir().unwrap();
        let profile = root.join("Other");
        let home = root.to_str().unwrap();
        let other = profile.to_str().unwrap();
        let only_profile = [("USERPROFILE", other)];
        assert_eq!(
            client_home(Platform::Windows, env(&only_profile)),
            Some(profile.clone())
        );
        for platform in [Platform::MacOs, Platform::Linux] {
            assert_eq!(client_home(platform, env(&only_profile)), None);
        }
        assert_eq!(
            client_home(
                Platform::Windows,
                env(&[("HOME", home), ("USERPROFILE", other)])
            ),
            Some(root.clone())
        );
        for invalid in ["", "relative"] {
            assert_eq!(
                client_home(Platform::Windows, env(&[("USERPROFILE", invalid)])),
                None
            );
            assert_eq!(
                client_home(
                    Platform::Windows,
                    env(&[("HOME", invalid), ("USERPROFILE", other)])
                ),
                None
            );
        }
    }

    #[test]
    fn macos_and_linux_use_the_folders_vapor_always_used() {
        for platform in [Platform::MacOs, Platform::Linux] {
            let folders =
                Folders::resolve(platform, env(&[("HOME", "/home/user")]), nothing_exists).unwrap();
            assert_eq!(folders.config, Path::new("/home/user/.config/vapor"));
            assert_eq!(folders.data, Path::new("/home/user/.local/share/vapor"));
            assert_eq!(folders.state, Path::new("/home/user/.local/state/vapor"));
            assert_eq!(folders.runtime, folders.state);
        }
    }

    #[test]
    fn linux_honours_xdg_only_where_the_old_folder_does_not_exist() {
        let vars = env(&[
            ("HOME", "/home/user"),
            ("XDG_CONFIG_HOME", "/xdg/config"),
            ("XDG_DATA_HOME", "/xdg/data"),
            ("XDG_STATE_HOME", "relative/state"),
        ]);
        let existing = |p: &Path| p == Path::new("/home/user/.local/share/vapor");
        let folders = Folders::resolve(Platform::Linux, vars, existing).unwrap();
        assert_eq!(folders.config, Path::new("/xdg/config/vapor"));
        // A host that already has its data keeps it where it is.
        assert_eq!(folders.data, Path::new("/home/user/.local/share/vapor"));
        // A relative XDG path is ignored, as the XDG rules say.
        assert_eq!(folders.state, Path::new("/home/user/.local/state/vapor"));
    }

    // [prompt.default] Saving a model also creates a connections lock.
    // A second process must find the same settings after that folder appears.
    #[test]
    fn a_new_legacy_folder_never_hides_an_xdg_config_file() {
        let legacy = Path::new("/home/user/.config/vapor");
        let xdg = Path::new("/xdg/vapor");
        let vars = || env(&[("HOME", "/home/user"), ("XDG_CONFIG_HOME", "/xdg")]);
        let initial = Folders::resolve(Platform::Linux, vars(), nothing_exists).unwrap();
        assert_eq!(initial.config, xdg);
        let restart = Folders::resolve(Platform::Linux, vars(), |p| p == legacy).unwrap();
        let current = |platform, both| {
            choose_settings(&restart.config, platform, Some("/xdg".into()), |file| {
                file == xdg.join("config.toml") || both && file == legacy.join("config.toml")
            })
        };
        assert_eq!(current(Platform::Linux, false), initial.config);
        assert_eq!(current(Platform::Linux, true), legacy);
        assert_eq!(current(Platform::MacOs, false), legacy);
        assert_eq!(restart.config, legacy);
    }

    #[test]
    fn macos_ignores_xdg() {
        let vars = env(&[("HOME", "/Users/user"), ("XDG_CONFIG_HOME", "/xdg/config")]);
        let folders = Folders::resolve(Platform::MacOs, vars, nothing_exists).unwrap();
        assert_eq!(folders.config, Path::new("/Users/user/.config/vapor"));
    }

    #[test]
    fn windows_uses_app_data_folders() {
        let vars = env(&[
            ("APPDATA", r"C:\Users\user\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\user\AppData\Local"),
        ]);
        // Windows paths are only absolute when the tests run on Windows.
        if let Some(folders) = Folders::resolve(Platform::Windows, vars, nothing_exists) {
            assert!(folders.config.ends_with("Vapor"));
            assert_eq!(folders.runtime, folders.data);
        }
        let vars = env(&[("APPDATA", "/roaming"), ("LOCALAPPDATA", "/local")]);
        let folders = Folders::resolve(Platform::Windows, vars, nothing_exists);
        if cfg!(unix) {
            let folders = folders.unwrap();
            assert_eq!(folders.config, Path::new("/roaming/Vapor"));
            assert_eq!(folders.data, Path::new("/local/Vapor"));
        }
    }

    #[test]
    fn the_xdg_choice_is_made_once_and_kept() {
        let cell = OnceLock::new();
        let vars = || env(&[("HOME", "/home/user"), ("XDG_STATE_HOME", "/xdg/state")]);
        let first = once(&cell, || {
            Folders::resolve(Platform::Linux, vars(), nothing_exists)
        });
        // The old folder appears later; the folders already handed out do not move.
        let old_exists = |p: &Path| p == Path::new("/home/user/.local/state/vapor");
        let again = once(&cell, || {
            Folders::resolve(Platform::Linux, vars(), old_exists)
        });
        assert_eq!(first, again);
        assert_eq!(again.unwrap().state, Path::new("/xdg/state/vapor"));
    }

    #[test]
    fn the_account_home_is_absolute_where_the_platform_has_accounts() {
        let home = account_home();
        if cfg!(unix) {
            assert!(home.as_ref().is_some_and(|h| h.is_absolute()), "{home:?}");
        } else {
            assert_eq!(home, None);
        }
    }

    #[test]
    fn a_missing_or_relative_home_is_unknown_not_guessed() {
        for platform in [Platform::MacOs, Platform::Linux] {
            assert_eq!(Folders::resolve(platform, env(&[]), nothing_exists), None);
            assert_eq!(
                Folders::resolve(platform, env(&[("HOME", "")]), nothing_exists),
                None
            );
            assert_eq!(
                Folders::resolve(platform, env(&[("HOME", "home")]), nothing_exists),
                None
            );
        }
        let only_roaming = env(&[("APPDATA", "/roaming")]);
        assert_eq!(
            Folders::resolve(Platform::Windows, only_roaming, nothing_exists),
            None
        );
        let home = env(&[("HOME", "/home/user")]);
        assert_eq!(
            Folders::resolve(Platform::Other, home, nothing_exists),
            None
        );
    }
}
