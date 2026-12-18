// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Bind one Windows daemon to its protected installation and data folders.

#[cfg(windows)]
use std::fs::File;
use std::io;
use std::path::Path;

/// Hold this until the daemon has stopped serving and closed its local stores.
#[must_use]
pub struct Profile {
    #[cfg(windows)]
    _handles: Vec<File>,
}

impl Profile {
    /// On Windows the private profile must be complete before serving requests.
    pub fn requires_local_token(&self) -> bool {
        cfg!(windows)
    }
}

pub fn acquire(home: &Path, state: Option<&Path>) -> io::Result<Profile> {
    #[cfg(windows)]
    {
        native::acquire(home, state)
    }
    #[cfg(not(windows))]
    {
        let _ = (home, state);
        Ok(Profile {})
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
        std::fs::create_dir_all(dir)?;
        Ok(Profile {})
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
        let primary = prior_database(data, "vapor.db")?;
        let witness = prior_database(data, "vapor.db.session-views")?;
        if primary.is_none() && witness.is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for (name, existing) in [("vapor.db", primary), ("vapor.db.session-views", witness)] {
            handles.push(match existing {
                Some(file) => file,
                None => open(&data.join(name), Create::New)?,
            });
        }
        Ok(Profile { _handles: handles })
    }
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
