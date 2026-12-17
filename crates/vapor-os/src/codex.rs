// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private local transport for the Codex terminal.

use std::{io, path::Path};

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
