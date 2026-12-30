// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A database has one daemon at a time. On Windows, that daemon also holds its protected
//! installation and data folders.

use std::fs::File;
use std::io;
use std::path::Path;

/// Hold this until the daemon has stopped serving and closed its local stores.
#[must_use]
pub struct Profile {
    #[cfg(windows)]
    _handles: Vec<File>,
    /// The system gives this lock back when the process ends, however it ends.
    #[cfg(not(windows))]
    lock: Option<File>,
}

impl Profile {
    /// On Windows the private profile must be complete before serving requests.
    pub fn requires_local_token(&self) -> bool {
        cfg!(windows)
    }

    /// Leaves the sentence that a second daemon ends with. Windows lets nobody else read a
    /// locked file.
    pub fn announce(&self, runs: &str) -> io::Result<()> {
        #[cfg(windows)]
        {
            let _ = runs;
            Ok(())
        }
        #[cfg(not(windows))]
        match self.lock.as_ref() {
            Some(mut lock) => io::Write::write_all(&mut lock, runs.as_bytes()),
            None => Ok(()),
        }
    }
}

/// Closing the file gives the lock back too, but not at once: a program that starts at this
/// moment has a copy of it.
#[cfg(not(windows))]
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.lock.as_ref().map(File::unlock);
    }
}

/// Call this before the database opens. While another daemon has it, this waits a few seconds
/// for one that is closing. The error is `ResourceBusy` then, and says what runs.
pub fn acquire(home: &Path, state: Option<&Path>) -> io::Result<Profile> {
    #[cfg(windows)]
    {
        native::acquire(home, state)
    }
    #[cfg(not(windows))]
    {
        use std::time::{Duration, Instant};
        let end = Instant::now() + Duration::from_secs(10);
        unix::claim(&unix::database_folder(home, state), || {
            std::thread::sleep(Duration::from_millis(50));
            Instant::now() < end
        })
    }
}

#[cfg(not(windows))]
mod unix {
    use super::*;
    use crate::private_file::{Create, create_dir, open};
    use std::fs::TryLockError;
    use std::io::Read;
    use std::path::PathBuf;

    /// The database lies beside a state file that has another place than usual.
    pub(super) fn database_folder(home: &Path, state: Option<&Path>) -> PathBuf {
        let database = crate::paths::default_vapor_db_path(home);
        let usual = home.join(".config/vapor");
        match state.and_then(Path::parent) {
            Some(here) if here.as_os_str().is_empty() => ".".into(),
            Some(dir) if dir != usual => dir.into(),
            _ => database.parent().unwrap_or(home).into(),
        }
    }

    /// `again` waits, and says whether to try once more.
    pub(super) fn claim(dir: &Path, mut again: impl FnMut() -> bool) -> io::Result<Profile> {
        if !dir.is_dir() {
            create_dir(dir, true)?;
        }
        let lock = open(&dir.join("database.lock"), Create::OpenOrCreate)?;
        while let Err(error) = lock.try_lock() {
            match error {
                TryLockError::WouldBlock if again() => {}
                TryLockError::WouldBlock => {
                    let mut runs = String::new();
                    let _ = lock.take(1000).read_to_string(&mut runs);
                    if runs.is_empty() {
                        runs = "Another vapord already uses this database.".into();
                    }
                    return Err(io::Error::new(io::ErrorKind::ResourceBusy, runs));
                }
                TryLockError::Error(error) => return Err(error),
            }
        }
        lock.set_len(0)?;
        Ok(Profile { lock: Some(lock) })
    }
}

/// Keep the parent fixed across publication. Reject a Windows profile if
/// another account can already access the file. Never change an existing ACL.
pub fn hold_parent_for_write(path: &Path) -> io::Result<Profile> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    #[cfg(windows)]
    {
        let handles = super::hold_private_dir(dir, true)?;
        native::check_existing(path)?;
        Ok(Profile { _handles: handles })
    }
    #[cfg(not(windows))]
    {
        // The host ID can be the first file beside config.toml. A new
        // folder must pass the same permission check as a saved default.
        if !dir.as_os_str().is_empty() && !dir.is_dir() {
            super::create_dir(dir, true)?;
        }
        Ok(Profile { lock: None })
    }
}

/// A Windows client checks the same profile and open credential as the issuer.
/// Never try a second home if access to the selected installation was revoked.
pub fn read_token(path: &Path) -> io::Result<String> {
    #[cfg(windows)]
    {
        use std::io::Read;
        let mut token = String::new();
        let file = open_entry(path)?;
        file.take(65).read_to_string(&mut token)?;
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(token)
    }
    #[cfg(not(windows))]
    {
        std::fs::read_to_string(path)
    }
}

/// Use the inspected entry for the whole read. A junction in the profile or
/// any ancestor must fail before a filename can reach another device.
pub fn open_entry(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        let _held =
            super::hold_private_dir(path.parent().ok_or(io::ErrorKind::InvalidInput)?, false)?;
        native::private(path)
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path)
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::private_file::{
        Create, hold_private_dir, open, open_regular, owned_private_regular,
    };

    pub(super) fn private(path: &Path) -> io::Result<File> {
        let file = open_regular(path)?;
        if !owned_private_regular(&file)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    pub(super) fn check_existing(path: &Path) -> io::Result<bool> {
        match private(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn claim(dir: &Path, name: &str, handles: &mut Vec<File>) -> io::Result<()> {
        handles.extend(hold_private_dir(dir, true)?);
        let lock = open(&dir.join(name), Create::OpenOrCreate)?;
        lock.try_lock().map_err(io::Error::from)?;
        handles.push(lock);
        Ok(())
    }

    // SQLite may unlink its journals. Keep the database handles fixed and
    // reject any detached journal before creating an unrelated empty store.
    fn prior_database(dir: &Path, name: &str) -> io::Result<Option<File>> {
        let active = match private(&dir.join(name)) {
            Ok(file) => Some(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        for suffix in ["-journal", "-wal", "-shm"] {
            if check_existing(&dir.join(format!("{name}{suffix}")))? && active.is_none() {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(active)
    }

    pub(super) fn acquire(home: &Path, state: Option<&Path>) -> io::Result<Profile> {
        if !home.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let config = home.join(".config/vapor");
        let mut handles = Vec::new();
        claim(&config, "host.lock", &mut handles)?;
        for name in ["host-id", "cloud.json"] {
            check_existing(&config.join(name))?;
        }
        let state_dir = state.and_then(Path::parent).unwrap_or(&config);
        if !state_dir.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let default = crate::paths::default_vapor_db_path(home);
        let data = if state_dir == config {
            default.parent().ok_or(io::ErrorKind::InvalidInput)?
        } else {
            state_dir
        };
        claim(data, "database.lock", &mut handles)?;
        if let Some(path) = state {
            check_existing(path)?;
        }
        check_existing(&state_dir.join("tasks.json"))?;
        check_existing(&data.join("local-token"))?;
        handles.push(match prior_database(data, "vapor.db")? {
            Some(file) => file,
            None => open(&data.join("vapor.db"), Create::New)?,
        });
        Ok(Profile { _handles: handles })
    }
}

#[cfg(all(unix, test))]
#[test]
fn a_database_has_one_daemon_at_a_time() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("data");
    let refused = || {
        let error = unix::claim(&dir, || false).err().expect("two owners");
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        error.to_string()
    };
    let mut first = Some(unix::claim(&dir, || false).unwrap());
    let unnamed = "Another vapord already uses this database.";
    assert_eq!(refused(), unnamed);
    let runs = "Vapor 1.2.3 already runs at http://127.0.0.1:1 as process 7.";
    first.as_ref().unwrap().announce(runs).unwrap();
    assert_eq!(refused(), runs);
    let _other = unix::claim(&home.path().join("other"), || false).unwrap();

    // The first one closes while the next one waits.
    let _next = unix::claim(&dir, || first.take().is_some()).unwrap();
    assert_eq!(refused(), unnamed, "that one is gone");
}

#[cfg(all(unix, test))]
#[test]
fn a_fresh_profile_can_save_a_default_model() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join(".config/vapor");
    let _parent = hold_parent_for_write(&folder.join("host-id")).unwrap();
    let metadata = folder.symlink_metadata().unwrap();
    // [prompt.default] The first write should leave a folder that the model
    // picker can lock, including when new files usually allow group writes.
    assert!(super::trusted_config(&metadata, false));
    assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
}

#[cfg(all(unix, test))]
#[test]
fn the_lock_lies_beside_the_database() {
    let folder = |state: Option<&str>| unix::database_folder(Path::new("/a"), state.map(Path::new));
    let usual = Path::new("/a/.local/share/vapor");
    assert_eq!(folder(None), usual);
    assert_eq!(folder(Some("/a/.config/vapor/pool.json")), usual);
    assert_eq!(folder(Some("/b/pool.json")), Path::new("/b"));
    assert_eq!(folder(Some("pool.json")), Path::new("."));
}

#[cfg(all(unix, test))]
#[test]
fn a_legacy_unix_pool_is_readable_before_the_next_private_save() {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("config");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let path = dir.join("pool.json");
    fs::write(&path, b"{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        io::read_to_string(open_entry(&path).unwrap()).unwrap(),
        "{}"
    );
    let _parent = hold_parent_for_write(&path).unwrap();
    let next = dir.join("next");
    super::open(&next, super::Create::New)
        .unwrap()
        .write_all(b"[]")
        .unwrap();
    fs::rename(&next, &path).unwrap();
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let saved = open_entry(&path).unwrap();
    assert!(super::owned_private_regular(&saved).unwrap());
    assert_eq!(io::read_to_string(saved).unwrap(), "[]");
}
