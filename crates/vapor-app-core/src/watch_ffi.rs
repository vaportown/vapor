// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! C entry points for a single Apple watch. Swift serializes access to each
//! handle. Any failed exchange retires it, including a short output buffer.

use crate::watch::{MAX_PICTURE, Watch};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use vapor_view::peer::Role;

pub struct VaporWatch(Option<Watch>);

/// The caller owns the authenticated carrier, its rate and byte bounds,
/// and immediate withdrawal on either endpoint. This opens no sockets.
#[cfg(feature = "paired-watch")]
#[unsafe(no_mangle)]
pub extern "C" fn vapor_watch_paired_new(host: bool) -> *mut VaporWatch {
    let role = if host { Role::Host } else { Role::Viewer };
    match catch_unwind(|| Watch::paired(role)) {
        Ok(Some(peer)) => Box::into_raw(Box::new(VaporWatch(Some(peer)))),
        _ => ptr::null_mut(),
    }
}

/// # Safety
/// `fd` must be an exclusively transferred connected UDP descriptor. It is
/// consumed even on failure. No other descriptor may mutate its connection.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vapor_watch_new(fd: i32, host: bool) -> *mut VaporWatch {
    // SAFETY: ownership of this valid descriptor passes from the Swift caller.
    let Some(socket) = (unsafe { vapor_os::watch::take_udp(fd) }) else {
        return ptr::null_mut();
    };
    let role = if host { Role::Host } else { Role::Viewer };
    match catch_unwind(|| Watch::new(socket, role)) {
        Ok(Some(peer)) => Box::into_raw(Box::new(VaporWatch(Some(peer)))),
        _ => ptr::null_mut(),
    }
}

/// # Safety
/// The handle must be live and exclusively borrowed. Input and output must be
/// disjoint buffers readable and writable for their respective lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vapor_watch_step(
    handle: *mut VaporWatch,
    operation: u8,
    input: *const u8,
    count: usize,
    output: *mut u8,
    capacity: usize,
) -> isize {
    // SAFETY: the caller serializes access and owns the live handle.
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return -1;
    };
    let Some(mut peer) = handle.0.take() else {
        return -1;
    };
    if count > MAX_PICTURE || (count != 0 && input.is_null()) || output.is_null() {
        return -1;
    }
    let data = if count == 0 {
        &[]
    } else {
        // SAFETY: the caller supplies a readable buffer of this bounded size.
        unsafe { std::slice::from_raw_parts(input, count) }
    };
    let Ok(Some(result)) = catch_unwind(AssertUnwindSafe(|| peer.step(operation, data))) else {
        return -1;
    };
    if result.len() > capacity {
        return -1;
    }
    // SAFETY: output is writable for capacity bytes and disjoint from Rust storage.
    unsafe { ptr::copy_nonoverlapping(result.as_ptr(), output, result.len()) };
    handle.0 = Some(peer);
    result.len() as isize
}

/// # Safety
/// Pass a live handle exactly once with no other outstanding access, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vapor_watch_free(handle: *mut VaporWatch) {
    if !handle.is_null() {
        // SAFETY: the caller transferred the unique allocation from a Watch constructor.
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, UdpSocket};

    #[cfg(feature = "paired-watch")]
    #[test]
    fn paired_ffi_retires_the_first_unsolicited_packet_without_writing() {
        let handle = vapor_watch_paired_new(false);
        if !vapor_os::watch::SUPPORTED {
            assert!(handle.is_null());
            return;
        }
        assert!(!handle.is_null());
        let mut result = [0x91; 12 * 1024];
        let packet = [1];
        for operation in [7, 1] {
            let count = usize::from(operation == 7);
            // SAFETY: the handle is exclusive and both buffers are valid,
            // disjoint and live until the synchronous step returns.
            let written = unsafe {
                vapor_watch_step(
                    handle,
                    operation,
                    packet.as_ptr(),
                    count,
                    result.as_mut_ptr(),
                    result.len(),
                )
            };
            assert_eq!(written, -1);
            assert!(result.iter().all(|&b| b == 0x91));
        }
        // SAFETY: this is the sole owner, with no outstanding accesses.
        unsafe { vapor_watch_free(handle) };
    }

    #[test]
    fn short_c_buffer_retires_the_connection_and_preserves_the_output() {
        if !vapor_os::watch::SUPPORTED {
            return;
        }
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect(other.local_addr().unwrap()).unwrap();
        let peer = Watch::new(socket, Role::Viewer).unwrap();
        let mut handle = VaporWatch(Some(peer));
        let mut out = [99; 32];
        for _ in 0..2 {
            // SAFETY: one exclusive handle, zero input, and the full writable
            // buffer. An offer always needs its SDP beyond the digest.
            let result = unsafe {
                vapor_watch_step(&mut handle, 1, ptr::null(), 0, out.as_mut_ptr(), out.len())
            };
            assert_eq!(result, -1);
            assert!(handle.0.is_none());
            assert_eq!(out, [99; 32]);
        }
    }
}
