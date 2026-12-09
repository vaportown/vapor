//! The folders Vapor keeps its files in.
//!
//! On macOS and Linux these are the folders Vapor has always used under the home folder:
//! `~/.config/vapor`, `~/.local/share/vapor`, `~/.local/state/vapor`, and
//! `~/.cache/vapor`. The daemon's socket lives in the state folder, so the runtime folder
//! is the state folder. On Linux an `XDG_*_HOME` variable that names an absolute folder is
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
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
    pub runtime: PathBuf,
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
const CACHE: Kind = Kind {
    under_home: ".cache",
    xdg: "XDG_CACHE_HOME",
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
                    cache: folder(&CACHE),
                })
            }
            Platform::Windows => {
                let roaming = absolute("APPDATA")?.join("Vapor");
                let local = absolute("LOCALAPPDATA")?.join("Vapor");
                Some(Self {
                    config: roaming,
                    data: local.clone(),
                    state: local.clone(),
                    cache: local.clone(),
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

/// The value in `cell`, resolving it the first time.
fn once(
    cell: &OnceLock<Option<Folders>>,
    resolve: impl FnOnce() -> Option<Folders>,
) -> Option<Folders> {
    cell.get_or_init(resolve).clone()
}

/// Where Vapor keeps its configuration, or `None` when that cannot be known.
pub fn config_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.config)
}

/// Where Vapor keeps data a person would back up.
pub fn data_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.data)
}

/// Where Vapor keeps its own state (pool, sessions, logs).
pub fn state_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.state)
}

/// Where Vapor keeps files it can make again.
pub fn cache_dir() -> Option<PathBuf> {
    Folders::current().map(|f| f.cache)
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
    fn macos_and_linux_use_the_folders_vapor_always_used() {
        for platform in [Platform::MacOs, Platform::Linux] {
            let folders =
                Folders::resolve(platform, env(&[("HOME", "/home/user")]), nothing_exists).unwrap();
            assert_eq!(folders.config, Path::new("/home/user/.config/vapor"));
            assert_eq!(folders.data, Path::new("/home/user/.local/share/vapor"));
            assert_eq!(folders.state, Path::new("/home/user/.local/state/vapor"));
            assert_eq!(folders.cache, Path::new("/home/user/.cache/vapor"));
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
            ("XDG_CACHE_HOME", "/xdg/cache"),
        ]);
        let existing = |p: &Path| p == Path::new("/home/user/.cache/vapor");
        let folders = Folders::resolve(Platform::Linux, vars, existing).unwrap();
        assert_eq!(folders.config, Path::new("/xdg/config/vapor"));
        assert_eq!(folders.data, Path::new("/xdg/data/vapor"));
        // A relative XDG path is ignored, as the XDG rules say.
        assert_eq!(folders.state, Path::new("/home/user/.local/state/vapor"));
        // A host that already has its cache keeps it where it is.
        assert_eq!(folders.cache, Path::new("/home/user/.cache/vapor"));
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
            assert_eq!(folders.cache, Path::new("/local/Vapor"));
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
