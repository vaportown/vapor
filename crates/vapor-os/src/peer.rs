// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which local process is on the other end of a connection, and whose descendant it
//! is. This is attribution among processes of the same user, not proof of who sent a
//! request: a process can leave the tree it was started in.
//!
//! - A Unix socket's peer comes from the socket itself (the caller asks its stream).
//! - A loopback TCP client is found by the socket it holds: on Linux through
//!   `/proc/net/tcp` and each process's descriptors, on macOS through `libproc`.
//!   Only processes this user may inspect are searched. Other platforms answer `None`.
//! - A process's parent comes from `/proc/<pid>/stat` on Linux and `libproc` on macOS.

use std::net::SocketAddr;

/// The parent of process `pid`, or `None` when it cannot be read.
pub fn parent_pid(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name is in parentheses and may hold spaces; the state and the
        // parent's pid follow its last parenthesis.
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(1)?.parse().ok()
    }
    #[cfg(target_os = "macos")]
    {
        let pid = libc::c_int::try_from(pid).ok().filter(|p| *p > 0)?;
        // The short form answers for processes of other users too.
        // SAFETY: proc_bsdshortinfo is plain data; zeroes are valid for every field.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdshortinfo>() as libc::c_int;
        // SAFETY: the buffer is a live proc_bsdshortinfo of the size given.
        let wrote = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdshortinfo).cast(),
                size,
            )
        };
        (wrote == size).then_some(info.pbsi_ppid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Whether process `pid` is one of `ancestors` or descends from one. `None` when its
/// line of parents cannot be read to the top.
pub fn descends_from(pid: u32, ancestors: &[u32]) -> Option<bool> {
    let mut at = pid;
    for _ in 0..256 {
        if ancestors.contains(&at) {
            return Some(true);
        }
        if at <= 1 {
            return Some(false);
        }
        let parent = parent_pid(at)?;
        if parent == at {
            return Some(false);
        }
        at = parent;
    }
    None
}

/// The process holding the client end of a loopback TCP connection to `server` from
/// `client`, or `None` when it cannot be found.
pub fn loopback_client_pid(server: SocketAddr, client: SocketAddr) -> Option<u32> {
    if !server.ip().is_loopback() || !client.ip().is_loopback() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        linux::client_pid(server.port(), client.port())
    }
    #[cfg(target_os = "macos")]
    {
        macos::client_pid(server.port(), client.port())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// The inode of the TCP socket bound to `client_port` and connected to
    /// `server_port`, from the kernel's socket tables.
    fn socket_inode(server_port: u16, client_port: u16) -> Option<u64> {
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(text) = std::fs::read_to_string(table) else {
                continue;
            };
            for line in text.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let port = |field: &str| {
                    field
                        .rsplit_once(':')
                        .and_then(|(_, p)| u16::from_str_radix(p, 16).ok())
                };
                if fields.len() > 9
                    && port(fields[1]) == Some(client_port)
                    && port(fields[2]) == Some(server_port)
                {
                    return fields[9].parse().ok().filter(|inode| *inode != 0);
                }
            }
        }
        None
    }

    pub(super) fn client_pid(server_port: u16, client_port: u16) -> Option<u32> {
        let inode = socket_inode(server_port, client_port)?;
        let wanted = format!("socket:[{inode}]");
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if std::fs::read_link(fd.path()).is_ok_and(|l| l.as_os_str() == wanted.as_str()) {
                    return Some(pid);
                }
            }
        }
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    // `struct socket_fdinfo` from <sys/proc_info.h>: its size, and the offsets of the
    // fields read here. A reply of any other size is not read.
    const SOCKET_FDINFO_SIZE: usize = 792;
    const SOI_KIND: usize = 256;
    const INSI_FPORT: usize = 264;
    const INSI_LPORT: usize = 268;
    const SOCKINFO_TCP: i32 = 2;
    const PROC_PIDFDSOCKETINFO: libc::c_int = 3;

    fn all_pids() -> Vec<libc::c_int> {
        // SAFETY: a null buffer asks for the count only.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0 as libc::c_int; count as usize + 64];
        let bytes = (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int;
        // SAFETY: the buffer holds `bytes` bytes of c_int.
        let got = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        pids.truncate(got.max(0) as usize);
        pids
    }

    fn socket_fds(pid: libc::c_int) -> Vec<i32> {
        // SAFETY: a null buffer asks for the size only.
        let size =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if size <= 0 {
            return Vec::new();
        }
        let each = std::mem::size_of::<libc::proc_fdinfo>();
        let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(size as usize / each + 16);
        let room = (fds.capacity() * each) as libc::c_int;
        // SAFETY: the buffer has room for `room` bytes of proc_fdinfo.
        let wrote = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), room)
        };
        if wrote <= 0 {
            return Vec::new();
        }
        // SAFETY: the call filled `wrote` bytes of whole proc_fdinfo entries.
        unsafe { fds.set_len((wrote as usize / each).min(fds.capacity())) };
        fds.iter()
            .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
            .map(|fd| fd.proc_fd)
            .collect()
    }

    fn port_at(info: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([info[at], info[at + 1]])
    }

    pub(super) fn client_pid(server_port: u16, client_port: u16) -> Option<u32> {
        let mut info = vec![0u8; SOCKET_FDINFO_SIZE];
        for pid in all_pids() {
            if pid <= 0 {
                continue;
            }
            for fd in socket_fds(pid) {
                // SAFETY: the buffer holds SOCKET_FDINFO_SIZE bytes.
                let wrote = unsafe {
                    libc::proc_pidfdinfo(
                        pid,
                        fd,
                        PROC_PIDFDSOCKETINFO,
                        info.as_mut_ptr().cast(),
                        SOCKET_FDINFO_SIZE as libc::c_int,
                    )
                };
                if wrote as usize != SOCKET_FDINFO_SIZE {
                    continue;
                }
                let kind = i32::from_ne_bytes(info[SOI_KIND..SOI_KIND + 4].try_into().ok()?);
                if kind == SOCKINFO_TCP
                    && port_at(&info, INSI_LPORT) == client_port
                    && port_at(&info, INSI_FPORT) == server_port
                {
                    return u32::try_from(pid).ok();
                }
            }
        }
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn this_process_descends_from_its_parent() {
        let me = std::process::id();
        // SAFETY: getppid has no arguments and cannot fail.
        let parent = unsafe { libc::getppid() } as u32;
        assert_eq!(parent_pid(me), Some(parent));
        assert_eq!(descends_from(me, &[parent]), Some(true));
        assert_eq!(descends_from(me, &[me]), Some(true));
        assert_eq!(descends_from(1, &[me]), Some(false));
        assert_eq!(descends_from(me, &[]), Some(false));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_loopback_client_in_this_process_is_found() {
        crate::isolated_ownership_test(|| {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let server_addr = server.local_addr().unwrap();
            let client = std::net::TcpStream::connect(server_addr).unwrap();
            let (_accepted, client_addr) = server.accept().unwrap();
            assert_eq!(client.local_addr().unwrap(), client_addr);
            assert_eq!(
                loopback_client_pid(server_addr, client_addr),
                Some(std::process::id())
            );
        });
    }
}
