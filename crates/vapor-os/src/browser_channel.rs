// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The paired Mac forwards an opaque request to one fixed Browser endpoint.
//! The channel carries no local commands or account credentials.

use std::{io, path::Path};

pub const MAX_REQUEST: usize = 16 * 1024;
pub const MAX_REPLY: usize = 512 * 1024;

/// CryptoKit's X-Wing key exchange requires macOS 26 or later.
pub fn supported() -> bool {
    cfg!(target_os = "macos")
        && crate::host::os_version()
            .and_then(|v| v.split('.').next()?.parse::<u32>().ok())
            .is_some_and(|major| major >= 26)
}

/// One big-endian length, one body, and EOF in each direction. Dropping
/// this future also drops the stream when a relay connection ends.
pub async fn exchange(home: &Path, request: &[u8]) -> io::Result<Vec<u8>> {
    if !supported() {
        return Err(crate::unsupported("paired browser tabs"));
    }
    #[cfg(unix)]
    {
        local::forward(home, request).await
    }
    #[cfg(not(unix))]
    {
        let _ = (home, request);
        Err(crate::unsupported("paired browser tabs"))
    }
}

#[cfg(unix)]
mod local {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn endpoint(home: &Path) -> io::Result<(std::path::PathBuf, u32, u64, u64)> {
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        let mut path = home.to_owned();
        for component in [".config", "vapor"] {
            path.push(component);
            let dir = path.symlink_metadata()?;
            if !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o022 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        path.push("browser-view.sock");
        let socket = path.symlink_metadata()?;
        if !socket.file_type().is_socket() || socket.uid() != uid || socket.mode() & 0o777 != 0o600
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((path, uid, socket.dev(), socket.ino()))
    }

    pub(super) async fn forward(home: &Path, request: &[u8]) -> io::Result<Vec<u8>> {
        if !(1..=MAX_REQUEST).contains(&request.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let expected = endpoint(home)?;
        let mut socket = tokio::net::UnixStream::connect(&expected.0).await?;
        if socket.peer_cred()?.uid() != expected.1 || endpoint(home)? != expected {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        socket.write_u32(request.len() as u32).await?;
        socket.write_all(request).await?;
        socket.shutdown().await?;
        let len = socket.read_u32().await? as usize;
        if !(1..=MAX_REPLY).contains(&len) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut reply = Vec::with_capacity(len);
        socket.take(len as u64 + 1).read_to_end(&mut reply).await?;
        if reply.len() != len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(reply)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::{PermissionsExt, symlink};

        #[tokio::test]
        async fn framed_exchange_rejects_truncation_extra_bytes_and_foreign_endpoints() {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join(".config/vapor");
            crate::private_file::create_dir(&root, true).unwrap();
            let path = root.join("browser-view.sock");
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            let set_mode =
                |n| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(n)).unwrap();
            set_mode(0o600);
            for (len, data, ok) in [
                (2, &b"ok"[..], true),
                (2, b"x", false),
                (1, b"xx", false),
                (0, b"", false),
                (MAX_REPLY as u32 + 1, b"", false),
            ] {
                let receive = async {
                    let (mut peer, _) =
                        tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept())
                            .await
                            .unwrap()
                            .unwrap();
                    let mut bytes = Vec::new();
                    peer.read_to_end(&mut bytes).await.unwrap();
                    assert_eq!(bytes, b"\0\0\0\x03ask");
                    peer.write_u32(len).await.unwrap();
                    peer.write_all(data).await.unwrap();
                };
                let (reply, ()) = tokio::join!(forward(home.path(), b"ask"), receive);
                assert_eq!(reply.ok().as_deref(), ok.then_some(data));
            }
            set_mode(0o660);
            assert_eq!(
                endpoint(home.path()).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            set_mode(0o600);
            let alt = root.join("other.sock");
            std::fs::rename(&path, &alt).unwrap();
            symlink(&alt, &path).unwrap();
            assert_eq!(
                endpoint(home.path()).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let alt = root.with_file_name("other-dir");
            std::fs::rename(&root, &alt).unwrap();
            symlink(alt, &root).unwrap();
            assert_eq!(
                endpoint(home.path()).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}

#[cfg(all(test, not(target_os = "macos")))]
#[tokio::test]
async fn unsupported_platform_never_connects() {
    assert!(!supported());
    assert_eq!(
        exchange(Path::new("."), b"a").await.unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}
