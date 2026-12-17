// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private local transport for the Codex terminal.

mod rollout;
pub use rollout::{Rollout, Writer, active_rollout};

use std::{io, path::Path};

/// A missing process inspection interface cannot corroborate a tool count.
pub const ACTIVE_ROLLOUT_SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};

/// Connect to the existing Codex control socket under this client's profile.
/// Never launch a new server or follow a caller-supplied connection address.
pub async fn control(
    home: &Path,
) -> io::Result<impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + use<>> {
    #[cfg(unix)]
    {
        let dir = home.join("app-server-control");
        let path = dir.join("app-server-control.sock");
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        let endpoint = || -> io::Result<_> {
            for folder in [home, dir.as_path()] {
                let meta = folder.symlink_metadata()?;
                if !folder.is_absolute()
                    || !meta.is_dir()
                    || meta.uid() != uid
                    || meta.mode() & 0o022 != 0
                {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            let meta = path.symlink_metadata()?;
            if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok((meta.dev(), meta.ino()))
        };
        let id = endpoint()?;
        let socket = tokio::net::UnixStream::connect(&path).await?;
        if socket.peer_cred()?.uid() != uid || endpoint()? != id {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(socket)
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        Err::<tokio::io::DuplexStream, _>(crate::unsupported("Codex control socket"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[tokio::test]
    async fn session_input_requires_a_private_local_control_socket() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let home = temp.path().canonicalize().unwrap();
        let dir = home.join("app-server-control");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("app-server-control.sock");
        let _server = tokio::net::UnixListener::bind(&path).unwrap();
        let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        let connect = || tokio::time::timeout(std::time::Duration::from_secs(2), control(&home));
        mode(0o600);
        assert!(connect().await.unwrap().is_ok());
        mode(0o666);
        assert!(connect().await.unwrap().is_err());
        mode(0o600);
        let redirect = home.join("redirect");
        symlink(&home, &redirect).unwrap();
        assert!(control(&redirect).await.is_err());
    }
}
