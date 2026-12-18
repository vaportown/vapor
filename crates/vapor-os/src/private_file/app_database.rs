// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

fn refused() -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, "Use a private app folder.")
}

/// A parent for temporary, uniquely named app libraries in integration tests.
/// Windows build agents may put their general temporary folder outside the
/// user's local data folder, where Vapor refuses to create a signing key.
pub fn app_test_parent() -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .ok_or_else(refused)
    }
    #[cfg(not(windows))]
    {
        fs::canonicalize(std::env::temp_dir())
    }
}

fn present(meta: io::Result<fs::Metadata>) -> io::Result<bool> {
    match meta {
        Ok(meta) if meta.is_file() && platform::private(&meta) => Ok(true),
        Ok(_) => Err(refused()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn current_sidecar(path: &Path, meta: io::Result<fs::Metadata>) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    // The last SQLite connection can unlink the WAL or shared memory during
    // lstat. Check that name once more, applying all checks to any replacement.
    if meta.as_ref().is_ok_and(|m| m.is_file() && m.nlink() == 0) {
        return present(fs::symlink_metadata(path));
    }
    present(meta)
}

fn app_folder(directory: &Path) -> io::Result<PathBuf> {
    if !directory.is_absolute()
        || directory.file_name().is_none()
        || directory
            .components()
            .any(|part| part == Component::ParentDir)
    {
        return Err(refused());
    }
    platform::folder(directory)
}

/// Open a private, non-database record for reading or an advisory lock.
/// Windows inherits the person's ACL only beneath their local app data root.
/// Never open a live SQLite database or sidecar through this helper.
pub fn open_app_record(path: &Path, create: bool) -> io::Result<Option<fs::File>> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(refused)?;
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(refused());
    }
    let folder = app_folder(path.parent().ok_or_else(refused)?)?;
    let record = folder.join(name);
    if !present(fs::symlink_metadata(&record))? {
        if !create {
            return Ok(None);
        }
        if let Err(error) = platform::create(&record)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return Err(error);
        }
    }
    let file = super::open_regular(&record)?;
    present(file.metadata())?;
    Ok(Some(file))
}

/// Prepare SQLite's file and check any pending journal before SQLite opens it.
/// The host supplies a dedicated folder under its data directory. Never change
/// an enclosing folder's permissions or open an active database descriptor here.
/// On Unix closing another descriptor can release the process's SQLite locks.
pub fn prepare_app_database(directory: &Path) -> io::Result<(PathBuf, bool)> {
    let folder = app_folder(directory)?;
    let path = folder.join("apps.db");
    let exists = present(fs::symlink_metadata(&path))?;
    for name in ["apps.db-wal", "apps.db-shm", "apps.db-journal"] {
        let sidecar = folder.join(name);
        let meta = fs::symlink_metadata(&sidecar);
        #[cfg(unix)]
        let found = current_sidecar(&sidecar, meta)?;
        #[cfg(not(unix))]
        let found = present(meta)?;
        if found && !exists {
            return Err(refused());
        }
    }
    let created = if exists {
        false
    } else {
        match platform::create(&path) {
            Ok(()) => true,
            Err(e)
                if e.kind() == ErrorKind::AlreadyExists
                    && present(fs::symlink_metadata(&path))? =>
            {
                false
            }
            Err(e) => return Err(e),
        }
    };
    Ok((path, created))
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    pub fn private(meta: &fs::Metadata) -> bool {
        // SAFETY: geteuid takes no arguments and returns this process's effective uid.
        let owner = unsafe { libc::geteuid() };
        meta.uid() == owner && meta.mode() & 0o077 == 0 && (meta.is_dir() || meta.nlink() == 1)
    }

    pub fn folder(path: &Path) -> io::Result<PathBuf> {
        super::super::create_dir(path, true)?;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_dir() || !private(&meta) {
            return Err(refused());
        }
        // System container paths can start with a platform alias such as /var.
        // Give SQLite the resolved path so it can require NOFOLLOW on every part.
        fs::canonicalize(path)
    }

    pub fn create(path: &Path) -> io::Result<()> {
        super::super::open(path, super::super::Create::New).map(drop)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::fs::MetadataExt;

    pub fn private(meta: &fs::Metadata) -> bool {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }

    pub fn folder(path: &Path) -> io::Result<PathBuf> {
        // Inherit the user's ACL only under their local application data folder.
        let root = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(refused)?;
        let relative = path.strip_prefix(&root).map_err(|_| refused())?;
        if !root.is_absolute() || relative.as_os_str().is_empty() {
            return Err(refused());
        }
        let mut current = root;
        let check = |path: &Path| {
            let meta = fs::symlink_metadata(path)?;
            if meta.is_dir() && private(&meta) {
                Ok(())
            } else {
                Err(refused())
            }
        };
        check(&current)?;
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(refused());
            };
            if name.to_string_lossy().contains(':') {
                return Err(refused());
            }
            current.push(name);
            if let Err(e) = fs::create_dir(&current)
                && e.kind() != ErrorKind::AlreadyExists
            {
                return Err(e);
            }
            check(&current)?;
        }
        Ok(current)
    }

    pub fn create(path: &Path) -> io::Result<()> {
        fs::File::create_new(path).map(drop)
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use super::*;

    pub fn private(_: &fs::Metadata) -> bool {
        false
    }
    pub fn folder(_: &Path) -> io::Result<PathBuf> {
        Err(crate::unsupported("private app data"))
    }
    pub fn create(_: &Path) -> io::Result<()> {
        Err(crate::unsupported("private app data"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_relative_or_traversing_paths() {
        for path in [Path::new("apps"), &std::env::temp_dir().join("foo/../apps")] {
            assert!(prepare_app_database(path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_retired_sidecar_requires_a_fresh_check_of_its_name() {
        use std::os::unix::fs::symlink;
        let folder = std::env::temp_dir().join(format!("app-wal-{}", rand::random::<u64>()));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("apps.db-shm");
        platform::create(&path).unwrap();
        let old = fs::File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(present(old.metadata()).is_err());
        assert!(!current_sidecar(&path, old.metadata()).unwrap());
        symlink("other", &path).unwrap();
        assert!(current_sidecar(&path, old.metadata()).is_err());
        fs::remove_file(&path).unwrap();
        platform::create(&path).unwrap();
        assert!(current_sidecar(&path, old.metadata()).unwrap());
        fs::hard_link(&path, folder.join("alias")).unwrap();
        assert!(current_sidecar(&path, old.metadata()).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn create_private_layers_keep_parent_modes_and_reject_unsafe_sqlite_files() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let root = std::env::temp_dir().join(format!("app-file-{}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        let set = |path: &Path, bits| {
            fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap()
        };
        set(&root, 0o755);
        let folder = root.join("data/apps");
        let (db, new) = prepare_app_database(&folder).unwrap();
        assert!(new);
        assert_eq!(mode(&root), 0o755);
        assert_eq!(mode(&root.join("data")), 0o700);
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&db), 0o600);
        assert_eq!(prepare_app_database(&folder).unwrap(), (db.clone(), false));
        let marks = folder.join("session.json");
        assert!(open_app_record(&marks, false).unwrap().is_none());
        assert!(!marks.exists());
        let created = open_app_record(&marks, true).unwrap().unwrap();
        assert_eq!(mode(&marks), 0o600);
        assert_eq!(created.metadata().unwrap().len(), 0);
        drop(created);
        set(&marks, 0o644);
        assert!(open_app_record(&marks, true).is_err());
        set(&marks, 0o600);
        let alias = folder.join("linked.json");
        fs::hard_link(&marks, &alias).unwrap();
        assert!(open_app_record(&marks, false).is_err());
        fs::remove_file(&alias).unwrap();
        symlink(&marks, &alias).unwrap();
        assert!(open_app_record(&alias, false).is_err());
        assert!(open_app_record(&alias, true).is_err());
        fs::remove_file(&alias).unwrap();
        set(&folder, 0o755);
        assert!(prepare_app_database(&folder).is_err());
        assert!(open_app_record(&marks, false).is_err());
        assert_eq!(mode(&folder), 0o755);
        set(&folder, 0o700);
        set(&db, 0o644);
        assert!(prepare_app_database(&folder).is_err());
        set(&db, 0o600);
        let link = root.join("alias");
        symlink(&folder, &link).unwrap();
        assert!(prepare_app_database(&link).is_err());
        let extra = folder.join("other.db");
        fs::hard_link(&db, &extra).unwrap();
        assert!(prepare_app_database(&folder).is_err());
        fs::remove_file(&extra).unwrap();
        for name in ["apps.db-wal", "apps.db-shm", "apps.db-journal"] {
            let path = folder.join(name);
            symlink(&db, &path).unwrap();
            assert!(prepare_app_database(&folder).is_err());
            fs::remove_file(path).unwrap();
        }
        fs::rename(&db, &extra).unwrap();
        symlink(&extra, &db).unwrap();
        assert!(prepare_app_database(&folder).is_err());
        fs::remove_file(&db).unwrap();
        fs::rename(extra, folder.join("apps.db-wal")).unwrap();
        assert!(prepare_app_database(&folder).is_err());
        assert!(!db.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
