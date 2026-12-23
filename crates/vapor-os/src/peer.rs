// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Which local process is on the other end of a connection, and whose descendant it
//! is. This is attribution among processes of the same user, not proof of who sent a
//! request: a process can leave the tree and the terminal session it was started in.
//!
//! - A Unix socket's peer comes from the socket itself (the caller asks its stream).
//! - A loopback TCP client is found by the socket it holds: on Linux through
//!   `/proc/net/tcp` and each process's descriptors, on macOS through `libproc`.
//!   On Windows the IP Helper table attributes a live endpoint to its owner.
//! - A process's parent comes from `/proc/<pid>/stat` on Linux `libproc` on macOS,
//!   and a Tool Help snapshot paired with live process times on Windows.

use std::net::SocketAddr;

#[cfg(windows)]
pub(crate) mod windows;

/// Identity of this particular lifetime of a PID, stable across daemon restart.
/// Its spelling is host-private. A caller comparing processes also binds the PID.
pub fn process_birth(pid: u32) -> Option<String> {
    birth(pid, false)
}

pub(crate) fn birth(pid: u32, own: bool) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid only reads the effective uid.
        if own
            && std::fs::metadata(format!("/proc/{pid}")).ok()?.uid() != unsafe { libc::geteuid() }
        {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Field 22 (starttime) is index 19 after the closing parenthesis of comm.
        let ticks: u64 = stat[stat.rfind(')')? + 1..]
            .split_whitespace()
            .nth(19)?
            .parse()
            .ok()?;
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let boot = boot.trim();
        if boot.len() != 36 || !boot.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return None;
        }
        Some(format!("{boot}/{ticks}"))
    }
    #[cfg(target_os = "macos")]
    {
        let pid = libc::c_int::try_from(pid).ok().filter(|pid| *pid > 0)?;
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of_val(&info) as libc::c_int;
        // SAFETY: libproc writes at most size bytes. The full BSD record is
        // initialized only on an exact-length result from this call.
        let copied = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if copied != size {
            return None;
        }
        // SAFETY: the complete record was written above.
        let info = unsafe { info.assume_init() };
        // SAFETY: geteuid only reads the effective uid.
        if own && info.pbi_uid != unsafe { libc::geteuid() } {
            return None;
        }
        Some(format!(
            "{}/{}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        ))
    }
    #[cfg(windows)]
    {
        let _ = own;
        windows::birth(pid).map(|ticks| ticks.to_string())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (pid, own);
        None
    }
}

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
    #[cfg(windows)]
    {
        windows::parent(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = pid;
        None
    }
}

#[cfg(windows)]
pub use windows::descends_from;

/// Whether process `pid` is one of `ancestors` or descends from one. `None` when its
/// line of parents cannot be read to the top.
#[cfg(not(windows))]
pub fn descends_from(pid: u32, ancestors: &[u32]) -> Option<bool> {
    climb(pid, parent_pid, |at| ancestors.contains(&at))
}

/// Whether process `pid` belongs to one of these wrappers: it runs under one, or its terminal
/// session or that of a program above it began under one. A program that outlives the one that
/// started it stays in its terminal session. `None` when that can't be told, also when the
/// program that began the terminal session of `pid` has ended.
pub fn belongs_to(pid: u32, wrappers: &[u32]) -> Option<bool> {
    #[cfg(unix)]
    {
        belongs(pid, wrappers, parent_pid, session_leader)
    }
    #[cfg(not(unix))]
    {
        descends_from(pid, wrappers)
    }
}

/// Whether `found` holds for `pid` or for a process above it, or `None` when the line of
/// parents can't be read to the top.
#[cfg(not(windows))]
fn climb(
    pid: u32,
    parent: impl Fn(u32) -> Option<u32>,
    found: impl Fn(u32) -> bool,
) -> Option<bool> {
    let mut at = pid;
    for _ in 0..256 {
        if found(at) {
            return Some(true);
        }
        if at <= 1 {
            return Some(false);
        }
        let parent = parent(at)?;
        if parent == at {
            return Some(false);
        }
        at = parent;
    }
    None
}

/// The rule of [`belongs_to`]. `leader` gives the process that began a terminal session.
#[cfg(unix)]
fn belongs(
    pid: u32,
    wrappers: &[u32],
    parent: impl Fn(u32) -> Option<u32>,
    leader: impl Fn(u32) -> Option<u32>,
) -> Option<bool> {
    // Linux gives 0 for a sender in another container.
    if pid == 0 {
        return None;
    }
    let runs_under = |at| climb(at, &parent, |at| wrappers.contains(&at)) == Some(true);
    if climb(pid, &parent, |at| {
        wrappers.contains(&at) || leader(at).is_some_and(runs_under)
    })? {
        return Some(true);
    }
    let first = leader(pid)?;
    (first <= 1 || parent(first).is_some()).then_some(false)
}

#[cfg(unix)]
fn session_leader(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: getsid only looks the process up.
    u32::try_from(unsafe { libc::getsid(pid) }).ok()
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
    #[cfg(windows)]
    {
        windows::connection_owner(client, server)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Whether the named process owns the accepted side of this exact loopback connection.
pub fn owns_loopback_connection(pid: u32, local: SocketAddr, remote: SocketAddr) -> bool {
    if pid == 0 || !local.ip().is_loopback() || !remote.ip().is_loopback() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        linux::owns_connection(pid, local, remote)
    }
    #[cfg(target_os = "macos")]
    {
        macos::owns_connection(pid, local, remote)
    }
    #[cfg(windows)]
    {
        windows::connection_owner(local, remote) == Some(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        false
    }
}

/// Whether the wrapper `root` or a program that belongs to it holds the end `local` of this
/// loopback connection. Only their sockets are read, so this takes far less time than
/// [`loopback_client_pid`], which looks through every process.
pub fn held_under(root: u32, local: SocketAddr, remote: SocketAddr) -> bool {
    // `root` asks most often, so it comes first.
    if owns_loopback_connection(root, local, remote) {
        return true;
    }
    #[cfg(target_os = "linux")]
    let processes = linux::processes();
    #[cfg(target_os = "macos")]
    let processes = macos::processes();
    #[cfg(windows)]
    let processes = windows::connection_owner(local, remote).into_iter();
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let processes = std::iter::empty();
    let processes: Vec<u32> = processes.collect();
    let one_holds_it = |is_its: fn(u32, &[u32]) -> Option<bool>| {
        let mut its = processes
            .iter()
            .filter(|&&pid| is_its(pid, &[root]) == Some(true));
        its.any(|&pid| owns_loopback_connection(pid, local, remote))
    };
    // Few programs outlive the one that started them, and it takes longer to find those.
    one_holds_it(descends_from) || one_holds_it(belongs_to)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::net::{IpAddr, SocketAddr};

    pub(super) fn processes() -> impl Iterator<Item = u32> {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
    }

    // Linux prints each native-endian 32-bit word in /proc/net/tcp{,6}.
    fn kernel_address(address: SocketAddr, ipv6: bool) -> Option<String> {
        let words = match address.ip() {
            IpAddr::V4(ip) if !ipv6 => vec![u32::from_ne_bytes(ip.octets())],
            ip if ipv6 => {
                let bytes = match ip {
                    IpAddr::V4(ip) => ip.to_ipv6_mapped().octets(),
                    IpAddr::V6(ip) => ip.octets(),
                };
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect()
            }
            _ => return None,
        };
        let hex: String = words.iter().map(|word| format!("{word:08X}")).collect();
        Some(format!("{hex}:{:04X}", address.port()))
    }

    pub(super) fn owns_connection(pid: u32, local: SocketAddr, remote: SocketAddr) -> bool {
        for (table, ipv6) in [("tcp", false), ("tcp6", true)] {
            let (Some(local), Some(remote)) =
                (kernel_address(local, ipv6), kernel_address(remote, ipv6))
            else {
                continue;
            };
            let Ok(sockets) = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")) else {
                continue;
            };
            let inode = sockets.lines().skip(1).find_map(|line| {
                let fields: Vec<_> = line.split_whitespace().take(10).collect();
                (fields.len() == 10
                    && fields[1] == local
                    && fields[2] == remote
                    && fields[3] == "01"
                    && fields[9] != "0")
                    .then(|| fields[9])
            });
            if let Some(inode) = inode {
                let wanted = format!("socket:[{inode}]");
                return std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                    fds.flatten().any(|fd| {
                        std::fs::read_link(fd.path())
                            .is_ok_and(|path| path.as_os_str() == wanted.as_str())
                    })
                });
            }
        }
        false
    }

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
        for pid in processes() {
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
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

    pub(super) fn processes() -> impl Iterator<Item = u32> {
        all_pids()
            .into_iter()
            .filter_map(|pid| u32::try_from(pid).ok().filter(|pid| *pid > 0))
    }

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

    fn socket_info(pid: libc::c_int, fd: i32, info: &mut [u8]) -> bool {
        // SAFETY: proc_pidfdinfo may fill only the provided storage.
        let bytes = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd,
                PROC_PIDFDSOCKETINFO,
                info.as_mut_ptr().cast(),
                info.len() as libc::c_int,
            )
        };
        bytes as usize == SOCKET_FDINFO_SIZE
    }

    pub(super) fn owns_connection(
        pid: u32,
        local: std::net::SocketAddr,
        remote: std::net::SocketAddr,
    ) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // Offsets within struct socket_fdinfo from <sys/proc_info.h>. IPv4 uses
        // the final four octets of struct in4in6_addr.
        const VFLAG: usize = 288;
        const FOREIGN: usize = 296;
        const LOCAL: usize = 312;
        let mut info = [0; SOCKET_FDINFO_SIZE];
        socket_fds(pid).into_iter().any(|fd| {
            if !socket_info(pid, fd, &mut info) {
                return false;
            }
            let matches_ip = |at: usize, ip| match ip {
                std::net::IpAddr::V4(ip) => {
                    (info[VFLAG] & 1 != 0 && info[at + 12..at + 16] == ip.octets())
                        || (info[VFLAG] & 2 != 0
                            && info[at..at + 16] == ip.to_ipv6_mapped().octets())
                }
                std::net::IpAddr::V6(ip) => {
                    info[VFLAG] & 2 != 0 && info[at..at + 16] == ip.octets()
                }
            };
            info[SOI_KIND..SOI_KIND + 4] == SOCKINFO_TCP.to_ne_bytes()
                && port_at(&info, INSI_LPORT) == local.port()
                && port_at(&info, INSI_FPORT) == remote.port()
                && matches_ip(LOCAL, local.ip())
                && matches_ip(FOREIGN, remote.ip())
        })
    }

    pub(super) fn client_pid(server_port: u16, client_port: u16) -> Option<u32> {
        let mut info = vec![0u8; SOCKET_FDINFO_SIZE];
        for pid in all_pids() {
            if pid <= 0 {
                continue;
            }
            for fd in socket_fds(pid) {
                if !socket_info(pid, fd, &mut info) {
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
        assert_eq!(belongs_to(me, &[parent]), Some(true));
        assert_eq!(belongs_to(1, &[me]), Some(false));
    }

    #[test]
    fn a_program_belongs_to_the_wrapper_whose_terminal_session_it_keeps() {
        // Each process with its parent and the leader of its terminal session.
        let table = [
            (1, 0, 1),
            (10, 1, 10),
            (20, 10, 20), // the person's shell
            (21, 20, 20),
            (30, 10, 30), // a wrapper
            (31, 30, 31), // its client
            (32, 31, 32), // a shell of the client
            (33, 32, 32),
            (34, 1, 31), // left behind by the client
            (35, 1, 32), // left behind by the client's shell
            (36, 35, 36),
            (37, 1, 99), // the leader has ended
            (38, 99, 38),
            (39, 1, 1),   // an app
            (40, 20, 40), // another wrapper, in the person's shell
            (41, 40, 41),
        ];
        let row = |pid| table.iter().find(|row| row.0 == pid);
        let parent = |pid| row(pid).map(|row| row.1);
        let leader = |pid| row(pid).map(|row| row.2);
        let whose = |pid| belongs(pid, &[30, 40], parent, leader);
        for pid in 30..=36 {
            assert_eq!(whose(pid), Some(true), "{pid}");
        }
        assert_eq!(whose(41), Some(true));
        for pid in [1, 10, 20, 21, 39] {
            assert_eq!(whose(pid), Some(false), "{pid}");
        }
        for pid in [0, 37, 38, 50] {
            assert_eq!(whose(pid), None, "{pid}");
        }
        assert_eq!(belongs(34, &[40], parent, leader), Some(false));
    }

    #[test]
    fn a_program_left_behind_still_belongs_to_the_wrapper_of_its_client() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut client = Command::new("sh");
        // The shell waits for the inner one, which leaves its program behind.
        client.args(["-c", "(sleep 1000 >&- & echo $!); echo; exec cat"]);
        client.stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: setsid is safe between fork and exec.
        unsafe {
            client.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut client = client.spawn().unwrap();
        let mut lines = BufReader::new(client.stdout.take().unwrap()).lines();
        let left = lines.next().unwrap().unwrap().parse::<u32>().unwrap();
        lines.next().unwrap().unwrap();

        let me = std::process::id();
        assert_eq!(belongs_to(left, &[me]), Some(true));
        assert_eq!(belongs_to(left, &[client.id()]), Some(true));
        assert_eq!(belongs_to(left, &[]), Some(false));
        client.kill().unwrap();
        client.wait().unwrap();
        assert_ne!(belongs_to(left, &[]), Some(false));
        // SAFETY: this signals the program that this test started.
        unsafe { libc::kill(left as libc::pid_t, libc::SIGKILL) };
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_connection_is_found_in_the_family_that_holds_it() {
        use std::process::{Command, Stdio};
        crate::isolated_ownership_test(|| {
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let remote = server.local_addr().unwrap();
            let client = std::net::TcpStream::connect(remote).unwrap();
            let local = client.local_addr().unwrap();
            let start = |stdin: Stdio| {
                let mut program = Command::new("cat");
                program.stdin(stdin).stdout(Stdio::null()).spawn().unwrap()
            };
            let mut holder = start(std::os::fd::OwnedFd::from(client).into());
            let mut other = start(Stdio::piped());
            assert!(held_under(std::process::id(), local, remote));
            assert!(held_under(holder.id(), local, remote));
            assert!(!held_under(other.id(), local, remote));
            assert!(!held_under(holder.id(), remote, local));
            for program in [&mut holder, &mut other] {
                program.kill().unwrap();
                program.wait().unwrap();
            }
        });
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
