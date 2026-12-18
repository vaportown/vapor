// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The Apple viewer uses the system WebRTC provider and hands off one
//! exclusively owned, connected UDP socket. Never substitute a test provider.

use std::net::UdpSocket;
use std::time::Instant;
use vapor_view::peer::{Peer, Role};

pub const SUPPORTED: bool = cfg!(target_vendor = "apple");

/// No provider is available on other platforms.
pub fn peer(role: Role, now: Instant) -> Option<Peer> {
    #[cfg(target_vendor = "apple")]
    {
        Some(Peer::new(role, now, vapor_view::peer::apple_crypto()))
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (role, now);
        None
    }
}

/// Receive one transferred socket. The caller still checks both endpoints
/// against the approved local route before using it.
///
/// # Safety
/// On Unix, a nonnegative descriptor must be valid and exclusively owned.
/// Ownership transfers here, including on failure.
pub unsafe fn take_udp(fd: i32) -> Option<UdpSocket> {
    #[cfg(unix)]
    {
        use std::os::fd::{FromRawFd, OwnedFd};
        if fd < 0 {
            return None;
        }
        // SAFETY: the caller transfers one valid descriptor, exactly once.
        let socket = socket2::Socket::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if !SUPPORTED || socket.r#type().ok()? != socket2::Type::DGRAM {
            return None;
        }
        Some(socket.into())
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        None
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::os::fd::IntoRawFd;

    #[test]
    fn consumes_only_the_right_socket_kind_on_supported_hosts() {
        let stream = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        // SAFETY: both owned descriptors transfer directly to the adapter.
        assert!(unsafe { take_udp(stream.into_raw_fd()) }.is_none());
        let socket = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        // SAFETY: the adapter consumes the descriptor on either outcome.
        assert_eq!(
            unsafe { take_udp(socket.into_raw_fd()) }.is_some(),
            SUPPORTED
        );
    }
}
