// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Attribute an established local TCP endpoint to a live process in this logon.
//! Refuse incomplete snapshots, stale process IDs and ambiguous connections.

use crate::private_file::windows::security::same_login;
use std::collections::HashMap;
use std::io;
use std::mem::{offset_of, size_of_val};
use std::net::SocketAddr;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::{
    Foundation::*,
    NetworkManagement::IpHelper::*,
    Networking::WinSock::AF_INET,
    System::{Diagnostics::ToolHelp::*, Threading::*},
};

fn open(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Open a non-inheritable query handle only. Wait requires SYNCHRONIZE.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess transferred ownership of the non-null handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn live(process: &OwnedHandle) -> Option<bool> {
    // SAFETY: The borrowed handle stays open throughout this zero-time check.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Some(true),
        WAIT_OBJECT_0 => Some(false),
        _ => None,
    }
}

pub(crate) fn is_alive(pid: u32) -> Option<bool> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Some(false);
    }
    match open(pid) {
        Ok(process) => live(&process),
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => Some(false),
        Err(_) => None,
    }
}

struct Process {
    id: u32,
    handle: OwnedHandle,
    start: u64,
}

impl Process {
    fn current_login(id: u32) -> Option<Self> {
        let handle = open(id).ok()?;
        if !same_login(&handle).ok()? {
            return None;
        }
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: The process handle is held. All four outputs are distinct and live.
        if unsafe {
            GetProcessTimes(
                handle.as_raw_handle(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
            || !live(&handle)?
        {
            return None;
        }
        let start = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (start != 0).then_some(Self { id, handle, start })
    }

    fn parent(&self, parents: &HashMap<u32, u32>) -> Option<Self> {
        let pid = *parents.get(&self.id)?;
        if pid == self.id || pid == 0 {
            return None;
        }
        let parent = Self::current_login(pid)?;
        // A newer process could have inherited a dead parent's number.
        (parent.start <= self.start && live(&self.handle)?).then_some(parent)
    }
}

pub(crate) fn birth(pid: u32) -> Option<u64> {
    Some(Process::current_login(pid)?.start)
}

pub(crate) fn age_secs(pid: u32) -> Option<u64> {
    let ticks = birth(pid)?;
    // FILETIME counts 100 ns intervals since 1601-01-01.
    let started = (ticks / 10_000_000).checked_sub(11_644_473_600)?;
    let now = std::time::UNIX_EPOCH.elapsed().ok()?.as_secs();
    now.checked_sub(started)
}

fn snapshot() -> Option<HashMap<u32, u32>> {
    // SAFETY: TH32CS_SNAPPROCESS requests process metadata only.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: The snapshot handle is owned and released exactly once.
    let table = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut parents = HashMap::new();
    // SAFETY: Entry is a full-sized, live output. Only parent and child IDs
    // from successful calls are retained, never paths or executable names.
    unsafe {
        if Process32FirstW(table.as_raw_handle(), &mut entry) == 0 {
            return None;
        }
        for _ in 0..65536 {
            if parents
                .insert(entry.th32ProcessID, entry.th32ParentProcessID)
                .is_some()
            {
                return None;
            }
            if Process32NextW(table.as_raw_handle(), &mut entry) == 0 {
                return (GetLastError() == ERROR_NO_MORE_FILES).then_some(parents);
            }
        }
    }
    None
}

pub(super) fn parent(pid: u32) -> Option<u32> {
    Some(Process::current_login(pid)?.parent(&snapshot()?)?.id)
}

/// Establish only the ancestry relevant to a live wrapper. Interactive Windows
/// shells can outlive their launchers. Once our verified ancestor predates all
/// candidate wrappers, older ancestors cannot have been launched by a wrapper.
pub fn descends_from(pid: u32, ancestors: &[u32]) -> Option<bool> {
    if ancestors.is_empty() {
        return Some(false);
    }
    let mut at = Process::current_login(pid)?;
    if ancestors.contains(&pid) {
        return Some(true);
    }
    let mut oldest = u64::MAX;
    for &id in ancestors {
        oldest = oldest.min(birth(id)?);
    }
    let parents = snapshot()?;
    for _ in 0..256 {
        if ancestors.contains(&at.id) {
            return Some(true);
        }
        if at.start < oldest {
            return Some(false);
        }
        at = at.parent(&parents)?;
    }
    None
}

fn tcp_rows() -> Option<Vec<u32>> {
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    let mut words = vec![0u32; 4096];
    for _ in 0..3 {
        let mut bytes = size_of_val(words.as_slice()) as u32;
        // SAFETY: The owner-PID IPv4 table contains DWORD fields only. The
        // size matches our actual aligned, initialized writable buffer.
        let result = unsafe {
            GetExtendedTcpTable(
                words.as_mut_ptr().cast(),
                &mut bytes,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        match result {
            NO_ERROR if bytes as usize <= size_of_val(words.as_slice()) => {
                words.truncate(bytes as usize / size_of::<u32>());
                return Some(words);
            }
            ERROR_INSUFFICIENT_BUFFER if bytes as usize <= MAX_BYTES => {
                words.resize((bytes as usize).div_ceil(size_of::<u32>()), 0);
            }
            _ => return None,
        }
    }
    None
}

fn lookup(local: SocketAddr, remote: SocketAddr, table: &[u32]) -> Option<u32> {
    let (SocketAddr::V4(local), SocketAddr::V4(remote)) = (local, remote) else {
        return None;
    };
    let count = *table.first()? as usize;
    let header = offset_of!(MIB_TCPTABLE_OWNER_PID, table);
    let stride = size_of::<MIB_TCPROW_OWNER_PID>();
    let end = header.checked_add(count.checked_mul(stride)?)?;
    if end > size_of_val(table) {
        return None;
    }
    let mut owner = None;
    for i in 0..count {
        // SAFETY: Header, count and complete rows fit the initialized bytes
        // above. MIB_TCPROW_OWNER_PID consists solely of six DWORD fields.
        let row = unsafe {
            table
                .as_ptr()
                .cast::<u8>()
                .add(header + i * stride)
                .cast::<MIB_TCPROW_OWNER_PID>()
                .read_unaligned()
        };
        if row.dwState == MIB_TCP_STATE_ESTAB as u32
            && row.dwLocalAddr.to_ne_bytes() == local.ip().octets()
            && row.dwRemoteAddr.to_ne_bytes() == remote.ip().octets()
            && u16::from_be(row.dwLocalPort as u16) == local.port()
            && u16::from_be(row.dwRemotePort as u16) == remote.port()
        {
            if owner.is_some() {
                return None;
            }
            owner = Some(row.dwOwningPid);
        }
    }
    owner.filter(|&id| id != 0)
}

pub(super) fn connection_owner(local: SocketAddr, remote: SocketAddr) -> Option<u32> {
    let id = lookup(local, remote, &tcp_rows()?)?;
    let process = Process::current_login(id)?;
    (lookup(local, remote, &tcp_rows()?)? == id && live(&process.handle)?).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::{loopback_client_pid, owns_loopback_connection};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn tcp_table_requires_one_complete_established_connection() {
        let local: SocketAddr = "127.0.0.1:5566".parse().unwrap();
        let remote: SocketAddr = "127.0.0.1:7845".parse().unwrap();
        let addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let mut raw = vec![
            1,
            MIB_TCP_STATE_ESTAB as u32,
            addr,
            u32::from(local.port().to_be()),
            addr,
            u32::from(remote.port().to_be()),
            1337,
        ];
        assert_eq!(lookup(local, remote, &raw), Some(1337));
        assert_eq!(lookup(remote, local, &raw), None);
        assert_eq!(
            lookup("127.0.0.2:5566".parse().unwrap(), remote, &raw),
            None
        );
        for i in 0..raw.len() {
            assert_eq!(lookup(local, remote, &raw[..i]), None);
        }
        let state = raw[1];
        raw[1] = MIB_TCP_STATE_TIME_WAIT as u32;
        assert_eq!(lookup(local, remote, &raw), None);
        raw[1] = state;
        raw.extend_from_within(1..7);
        raw[0] = 2;
        assert_eq!(lookup(local, remote, &raw), None);
    }

    #[test]
    fn local_connection_is_attributed_in_both_directions() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let timeout = Duration::from_secs(3);
        let client = TcpStream::connect_timeout(&addr, timeout).unwrap();
        server.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + timeout;
        let (_accepted, peer) = loop {
            match server.accept() {
                Ok(pair) => break pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("loopback accept: {e}"),
            }
        };
        let id = std::process::id();
        assert_eq!(peer, client.local_addr().unwrap());
        assert_eq!(loopback_client_pid(addr, peer), Some(id));
        assert!(owns_loopback_connection(id, addr, peer));
        assert!(owns_loopback_connection(id, peer, addr));
        assert!(!owns_loopback_connection(id + 1, peer, addr));
        assert!(!owns_loopback_connection(
            id,
            "127.0.0.2:0".parse().unwrap(),
            addr
        ));
        assert_eq!(
            live(&Process::current_login(id).unwrap().handle),
            Some(true)
        );
        assert!(age_secs(id).is_some());
        assert_eq!(descends_from(id, &[id]), Some(true));
        assert_eq!(descends_from(id, &[u32::MAX]), None);
        assert_eq!(is_alive(0), Some(false));
        assert_eq!(is_alive(u32::MAX), Some(false));
    }
}
