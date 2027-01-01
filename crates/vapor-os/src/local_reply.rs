// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A local parent can send a bounded reply to a command inside one live
//! child process tree. The caller must protect the contents independently.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
const LINKS: &str = "session-links";

/// The wrapper's socket folder. Windows uses a local pipe without a folder.
pub fn directory() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        Some(crate::paths::runtime_dir()?.join(LINKS))
    }
}

pub fn endpoint(address: &str) -> Option<PathBuf> {
    endpoint_in(address, None)
}

/// A client with a separate home can use its wrapper's folder. It always
/// supplies the same validated address as a client sharing the wrapper's home.
pub fn endpoint_in(address: &str, folder: Option<PathBuf>) -> Option<PathBuf> {
    owner_pid(address)?;
    #[cfg(windows)]
    {
        let _ = folder;
        Some(address.into())
    }
    #[cfg(not(windows))]
    {
        let folder = folder.or_else(directory)?;
        (folder.is_absolute() && folder.ends_with(LINKS)).then(|| folder.join(address))
    }
}

#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};

/// Names in the private reply folder start with the wrapper PID. The
/// remaining identifier is a digest, never a credential.
pub fn socket_name(pid: u32, digest: &str) -> String {
    format!("{pid:08x}.{digest}")
}

pub fn owner_pid(name: &str) -> Option<u32> {
    let (prefix, id) = name.split_once('.')?;
    if prefix.len() != 8
        || id.len() != 24
        || !prefix
            .bytes()
            .chain(id.bytes())
            .all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    u32::from_str_radix(prefix, 16)
        .ok()
        .filter(|&pid| pid > 0 && pid <= i32::MAX as u32)
}

#[cfg(unix)]
fn unlink_owned(path: &Path, dev: u64, ino: u64) {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && (meta.dev(), meta.ino()) == (dev, ino)
        && meta.file_type().is_socket()
    {
        let _ = std::fs::remove_file(path);
    }
}

// SIGKILL prevents Drop. Only reclaim a socket when the owner is gone and
// the kernel confirms there is no listener. Bound work on a crowded folder.
#[cfg(unix)]
fn remove_abandoned(parent: &Path, uid: u32) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.take(256).flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(owner_pid) else {
            continue;
        };
        if crate::process::is_alive(pid) != Some(false) {
            continue;
        }
        if reclaim(&entry.path(), uid).is_none() {
            break;
        }
    }
}

/// Removes the socket at `path` when it belongs to `uid` and nothing listens on it.
/// `None` when no probe socket could be made.
#[cfg(unix)]
fn reclaim(path: &Path, uid: u32) -> Option<()> {
    use socket2::{Domain, SockAddr, Socket, Type};
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Some(());
    };
    if !meta.file_type().is_socket() || meta.uid() != uid {
        return Some(());
    }
    let Ok(addr) = SockAddr::unix(path) else {
        return Some(());
    };
    let probe = Socket::new(Domain::UNIX, Type::STREAM, None).ok()?;
    if probe.set_nonblocking(true).is_ok()
        && matches!(probe.connect(&addr), Err(e) if e.kind() == io::ErrorKind::ConnectionRefused)
    {
        unlink_owned(path, meta.dev(), meta.ino());
    }
    Some(())
}

/// One local endpoint. A dropped listener never removes a replacement.
pub struct Listener {
    #[cfg(windows)]
    pipe: windows::Pipe,
    #[cfg(unix)]
    socket: tokio::net::UnixListener,
    #[cfg(unix)]
    file: (std::path::PathBuf, u64, u64),
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            crate::private_file::create_dir(parent, true)?;
            let dir = std::fs::symlink_metadata(parent)?;
            // SAFETY: geteuid takes no arguments.
            if !dir.is_dir()
                || dir.uid() != unsafe { libc::geteuid() }
                || crate::private_file::is_private(&dir) != Some(true)
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(owner_pid)
                == Some(std::process::id())
            {
                remove_abandoned(parent, dir.uid());
                // An earlier program in this process, replaced by `exec`, left its
                // socket behind with no listener.
                let _ = reclaim(path, dir.uid());
            }
            let socket = tokio::net::UnixListener::bind(path)?;
            let meta = std::fs::symlink_metadata(path)?;
            Ok(Self {
                socket,
                file: (path.to_owned(), meta.dev(), meta.ino()),
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                pipe: windows::Pipe::bind(path)?,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(crate::unsupported("local process replies"))
        }
    }

    /// Check both the peer and the child's lifetime before preparing any bytes.
    /// A partial reply is unusable.
    pub async fn reply(
        &self,
        child: u32,
        birth: &str,
        make: impl FnOnce() -> Option<Vec<u8>>,
    ) -> io::Result<()> {
        #[cfg(unix)]
        {
            // In production the PTY owns this future and cancels it on exit.
            // A failed test client must not leave its server waiting forever.
            let accept = self.socket.accept();
            #[cfg(test)]
            let (stream, _) = tokio::time::timeout(std::time::Duration::from_secs(3), accept)
                .await
                .map_err(|_| io::ErrorKind::TimedOut)??;
            #[cfg(not(test))]
            let (stream, _) = accept.await?;
            if let Some(peer) = stream
                .peer_cred()
                .ok()
                .and_then(|c| c.pid())
                .and_then(|p| u32::try_from(p).ok())
                && crate::peer::belongs_to(peer, &[child]) == Some(true)
                && crate::peer::process_birth(child).as_deref() == Some(birth)
                && let Some(reply) = make()
            {
                // A fresh socket can take a small reply. A peer that closed
                // early must not prevent the next command from connecting.
                use tokio::io::AsyncWriteExt;
                let mut stream = stream;
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    stream.write_all(&reply),
                )
                .await;
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            self.pipe.reply(child, birth, make).await
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (child, birth, make);
            Err(crate::unsupported("local process replies"))
        }
    }
}

#[cfg(unix)]
impl Drop for Listener {
    fn drop(&mut self) {
        let (path, dev, ino) = &self.file;
        unlink_owned(path, *dev, *ino);
    }
}

/// Receive one frame without sending any credentials. Refuse trailing bytes.
pub async fn receive(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    #[cfg(unix)]
    {
        use tokio::io::AsyncReadExt;
        let mut packet = Vec::new();
        tokio::net::UnixStream::connect(path)
            .await?
            .take(limit.saturating_add(1))
            .read_to_end(&mut packet)
            .await?;
        if packet.len() as u64 > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(packet)
    }
    #[cfg(windows)]
    {
        windows::receive(path, limit).await
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, limit);
        Err(crate::unsupported("local process replies"))
    }
}

#[cfg(all(test, unix, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_a_session_link_name_can_follow_the_wrapper_folder() {
        let name = socket_name(42, &"b".repeat(24));
        let folder = PathBuf::from("/private/session-links");
        assert_eq!(
            endpoint_in(&name, Some(folder.clone())),
            Some(folder.join(&name))
        );
        assert!(endpoint_in(&name, Some("relative/session-links".into())).is_none());
        assert!(endpoint_in(&name, Some(folder.join("other"))).is_none());
        assert!(endpoint_in("../another", Some(folder)).is_none());
    }

    #[tokio::test]
    async fn only_the_live_child_gets_a_bounded_reply() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("private/socket");
        let server = Listener::bind(&path).unwrap();
        let pid = std::process::id();
        let birth = crate::peer::process_birth(pid).unwrap();
        for (child, stamp) in [(pid, "stale"), (u32::MAX, &*birth)] {
            let (result, denied) = tokio::join!(
                server.reply(child, stamp, || panic!(
                    "prepared a reply for an unrelated process"
                )),
                receive(&path, 4)
            );
            result.unwrap();
            assert!(denied.unwrap().is_empty());
        }
        // A disconnected caller must not break the listener.
        drop(tokio::net::UnixStream::connect(&path).await.unwrap());
        server.reply(pid, &birth, || Some(vec![1])).await.unwrap();
        let (result, oversized) = tokio::join!(
            server.reply(pid, &birth, || Some(vec![1; 5])),
            receive(&path, 4)
        );
        result.unwrap();
        assert_eq!(oversized.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let (result, accepted) = tokio::join!(
            server.reply(pid, &birth, || Some(vec![2; 4])),
            receive(&path, 4)
        );
        result.unwrap();
        assert_eq!(accepted.unwrap(), vec![2; 4]);
        drop(server);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_program_that_the_child_left_behind_gets_a_reply() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("private/socket");
        let server = Listener::bind(&path).unwrap();
        // The inner shell ends at once, and the program that it started asks for the reply.
        let script = r#"
            (perl -MIO::Socket::UNIX -e 'print IO::Socket::UNIX->new(shift)->getline' "$1" &)
            exec cat"#;
        let mut child = Command::new("sh");
        child.args(["-c", script, "sh"]).arg(&path);
        child.stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: setsid is safe between fork and exec.
        unsafe {
            child.pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let child = child.spawn().unwrap();
        let birth = crate::peer::process_birth(child.id()).unwrap();
        let replied = server.reply(child.id(), &birth, || Some(b"yes\n".to_vec()));
        replied.await.unwrap();
        assert_eq!(child.wait_with_output().unwrap().stdout, b"yes\n");
    }

    #[tokio::test]
    async fn the_next_launch_reclaims_only_dead_disconnected_socket_names() {
        crate::isolated_ownership_test(reclaim_disconnected);
    }

    fn reclaim_disconnected() {
        use std::os::unix::net::UnixListener;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let name = |pid, digit: &str| root.path().join(socket_name(pid, &digit.repeat(24)));
        let dead = i32::MAX as u32;
        let current = std::process::id();
        let abandoned = name(dead, "a");
        let connected = name(dead, "b");
        let alive = name(current, "c");
        let other = name(dead, "d");
        let unrelated = root.path().join("unrelated");
        let listener = UnixListener::bind(&abandoned).unwrap();
        // Another process can hold the socket open between fork and exec.
        let inherited = listener.try_clone().unwrap();
        drop(listener);
        drop(UnixListener::bind(&alive).unwrap());
        drop(UnixListener::bind(&unrelated).unwrap());
        let _listener = UnixListener::bind(&connected).unwrap();
        tempfile::NamedTempFile::new_in(root.path())
            .unwrap()
            .persist(&other)
            .unwrap();
        let _first = Listener::bind(&name(current, "e")).unwrap();
        assert!(abandoned.exists());
        drop(inherited);
        let _next = Listener::bind(&name(current, "f")).unwrap();
        assert!(!abandoned.exists());
        assert!(connected.exists() && alive.exists() && unrelated.exists() && other.exists());
    }

    #[tokio::test]
    async fn private_parent_and_owned_socket_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("private");
        let path = dir.join("socket");
        let server = Listener::bind(&path).unwrap();
        assert_eq!(
            crate::private_file::is_private(&std::fs::metadata(&dir).unwrap()),
            Some(true)
        );
        assert!(Listener::bind(&path).is_err());
        std::fs::rename(&path, dir.join("old")).unwrap();
        let replacement = Listener::bind(&path).unwrap();
        drop(server);
        assert!(path.exists());
        drop(replacement);
        assert!(!path.exists());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(Listener::bind(&dir.join("new")), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
    }
}
