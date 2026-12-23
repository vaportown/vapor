// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Persistent local installation identity shared by the CLI and daemon.
//! This is a host identity, separate from provider-account subjects and display names.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use vapor_proto::HostId;

/// Returns the host identity path, retained across cloud sign-in and sign-out.
pub fn host_id_path(home: &Path) -> PathBuf {
    home.join(".config/vapor/host-id")
}

fn cloud_config_path(home: &Path) -> PathBuf {
    home.join(".config/vapor/cloud.json")
}

/// The ID that an earlier version saved with its cloud sign-in. An oversized record cannot claim
/// a valid prefix followed by a different configuration.
fn load_legacy_host_id(home: &Path) -> Option<String> {
    use std::io::{BufReader, Read};
    #[derive(Deserialize)]
    struct LegacyIdentity {
        host_id: Option<String>,
    }
    let file = vapor_os::private_file::profile::open_entry(&cloud_config_path(home)).ok()?;
    let mut input = BufReader::new(file).take(16 * 1024 + 1);
    let identity: LegacyIdentity = serde_json::from_reader(&mut input).ok()?;
    identity.host_id.filter(|_| input.limit() > 0)
}

/// Whether an identifier can name a Vapor installation.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.' | b':'))
}

/// The opaque account ID stored by a successful cloud sign-in.
pub fn valid_user_id(id: &str) -> bool {
    id.len() <= 128 && valid_id(id)
}

fn read_id(path: &Path) -> std::io::Result<HostId> {
    use std::io::Read;
    let mut raw = String::new();
    vapor_os::private_file::profile::open_entry(path)?
        .take(512)
        .read_to_string(&mut raw)?;
    let id = raw.trim();
    if !valid_id(id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid persisted Vapor host identity",
        ));
    }
    Ok(HostId(id.to_string()))
}

/// The identity of this installation if it has one, without creating it. A daemon creates
/// it when it first starts, so a process that finds none is not on a daemon's machine.
#[must_use]
pub fn load_host_id(home: &Path) -> Option<HostId> {
    read_id(&host_id_path(home)).ok()
}

/// Stable machine identity lives independently of account sign-in and display name.
/// Existing enrolled IDs migrate once so their device-token binding remains valid.
pub fn load_or_create_host_id(home: &Path) -> std::io::Result<HostId> {
    use std::io::Write;
    let parent = home.join(".config/vapor");
    let path = host_id_path(home);
    match read_id(&path) {
        Ok(id) => return Ok(id),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let _profile = vapor_os::private_file::profile::hold_parent_for_write(&path)?;
    let id = load_legacy_host_id(home)
        .filter(|id| valid_id(id))
        .unwrap_or_else(|| format!("host_{:032x}", rand::random::<u128>()));
    let temporary = parent.join(format!(
        ".host-id.{}.{:032x}",
        std::process::id(),
        rand::random::<u128>()
    ));
    let mut owned_temporary = false;
    let result = (|| -> std::io::Result<()> {
        let mut file =
            vapor_os::private_file::open(&temporary, vapor_os::private_file::Create::New)?;
        owned_temporary = true;
        writeln!(file, "{id}")?;
        file.sync_all()?;
        drop(file);
        // Linking a complete file publishes it atomically without replacing another
        // process's identity if two daemon launches race at first install.
        std::fs::hard_link(&temporary, &path)
    })();
    if owned_temporary {
        let _ = std::fs::remove_file(&temporary);
    }
    match result {
        Ok(()) => Ok(HostId(id)),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read_id(&path),
        Err(error) => Err(error),
    }
}

/// Legacy local enrollments sometimes store a hostname or the literal local pin.
pub fn local_enrollment(
    account: &vapor_proto::AccountRecord,
    installation: Option<&HostId>,
    hostname: &str,
) -> bool {
    let local = |id: &HostId| Some(id) == installation || id.0 == hostname;
    account.host_id.as_ref().is_none_or(local)
        && account
            .pinned_host
            .as_ref()
            .is_none_or(|id| local(id) || id.0 == "local")
}

pub fn local_hostname() -> String {
    static HOSTNAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOSTNAME
        .get_or_init(|| {
            for key in ["HOSTNAME", "COMPUTERNAME"] {
                if let Ok(v) = std::env::var(key)
                    && !v.trim().is_empty()
                {
                    return v.trim().into();
                }
            }
            if let Ok(v) = std::fs::read_to_string("/etc/hostname")
                && !v.trim().is_empty()
            {
                return v.trim().into();
            }
            for program in ["/bin/hostname", "/usr/bin/hostname"] {
                if let Ok(out) = std::process::Command::new(program).arg("-s").output()
                    && out.status.success()
                    && !out.stdout.trim_ascii().is_empty()
                {
                    return String::from_utf8_lossy(out.stdout.trim_ascii()).into_owned();
                }
            }
            "local".into()
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_named_hosts_get_distinct_persisted_install_ids_and_restart_stable() {
        let root = std::env::temp_dir().join(format!(
            "vapor-host-identity-{:032x}",
            rand::random::<u128>()
        ));
        let first_home = root.join("first/MacBook-Pro");
        let second_home = root.join("second/MacBook-Pro");
        assert_eq!(load_host_id(&first_home), None);
        assert!(
            !host_id_path(&first_home).exists(),
            "looking for an identity never creates one"
        );
        let first = load_or_create_host_id(&first_home).unwrap();
        assert_eq!(load_host_id(&first_home), Some(first.clone()));
        let second = load_or_create_host_id(&second_home).unwrap();
        assert_ne!(first, second);
        assert_eq!(load_or_create_host_id(&first_home).unwrap(), first);
        assert_eq!(load_or_create_host_id(&second_home).unwrap(), second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(first_home.join(".config/vapor/host-id"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_first_launches_publish_one_complete_host_identity() {
        let home = std::sync::Arc::new(
            std::env::temp_dir().join(format!("vapor-host-race-{:032x}", rand::random::<u128>())),
        );
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let home = home.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    load_or_create_host_id(&home).unwrap()
                })
            })
            .collect();
        let ids: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert!(ids.iter().all(|id| id == &ids[0]));
        std::fs::remove_dir_all(&*home).unwrap();
    }

    #[test]
    fn enrolled_host_identity_migrates_once_and_survives_signout() {
        let home = std::env::temp_dir().join(format!(
            "vapor-host-migration-{:032x}",
            rand::random::<u128>()
        ));
        let config = cloud_config_path(&home);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let linked =
            r#"{"relay_url":"https://vapor.town","token":"fixture","host_id":"host-enrolled"}"#;
        std::fs::write(&config, linked).unwrap();
        assert_eq!(load_or_create_host_id(&home).unwrap().0, "host-enrolled");
        std::fs::write(&config, format!("{linked}{}{{}}", " ".repeat(16 * 1024))).unwrap();
        assert_eq!(load_legacy_host_id(&home), None);
        std::fs::remove_file(config).unwrap();
        assert_eq!(load_or_create_host_id(&home).unwrap().0, "host-enrolled");
        std::fs::remove_dir_all(home).unwrap();
    }
}
