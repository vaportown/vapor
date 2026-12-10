// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A STUN binding client that learns a socket's public address, without I/O.
//!
//! Behind a NAT, a device's own addresses are private and the other device cannot
//! reach them. [`Reflex`] asks a STUN server (the TURN server's UDP port) from one
//! local socket what address the request arrived from; that address becomes a
//! server-reflexive ICE candidate whose base is the same socket.

use std::net::SocketAddr;
use std::time::{Duration, Instant};
use turn_client_proto::stun::types::attribute::XorMappedAddress;
use turn_client_proto::stun::types::message::{
    BINDING, Message, MessageClass, MessageType, MessageWrite, MessageWriteVec, TransactionId,
};

/// The first retransmission interval; it doubles after each try.
pub const FIRST_RTO: Duration = Duration::from_millis(250);
/// Requests sent before the binding gives up (250 + 500 + 1000 + 2000 ms).
pub const TRIES: u32 = 4;

/// Where a binding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflexState {
    Pending,
    /// The address the server saw, and the round trip that found it.
    Mapped {
        addr: SocketAddr,
        rtt: Duration,
    },
    Failed,
}

/// One binding from one local socket to one STUN server.
#[derive(Debug)]
pub struct Reflex {
    local: SocketAddr,
    server: SocketAddr,
    transaction: TransactionId,
    request: Vec<u8>,
    first_sent: Option<Instant>,
    last_sent: Option<Instant>,
    next_send: Instant,
    rto: Duration,
    tries: u32,
    state: ReflexState,
}

impl Reflex {
    pub fn new(local: SocketAddr, server: SocketAddr, now: Instant) -> Self {
        let transaction = TransactionId::generate();
        let request = Message::builder(
            MessageType::from_class_method(MessageClass::Request, BINDING),
            transaction,
            MessageWriteVec::new(),
        )
        .finish();
        Self {
            local,
            server,
            transaction,
            request,
            first_sent: None,
            last_sent: None,
            next_send: now,
            rto: FIRST_RTO,
            tries: 0,
            state: ReflexState::Pending,
        }
    }

    pub fn local(&self) -> SocketAddr {
        self.local
    }

    pub fn server(&self) -> SocketAddr {
        self.server
    }

    pub fn state(&self) -> ReflexState {
        self.state
    }

    /// The next request to send from [`Reflex::local`] to [`Reflex::server`].
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.state != ReflexState::Pending || now < self.next_send {
            return None;
        }
        if self.tries >= TRIES {
            self.state = ReflexState::Failed;
            return None;
        }
        self.tries += 1;
        self.first_sent.get_or_insert(now);
        self.last_sent = Some(now);
        self.next_send = now + self.rto;
        self.rto *= 2;
        Some(self.request.clone())
    }

    /// When to call [`Reflex::poll_transmit`] next.
    pub fn poll_timeout(&self) -> Option<Instant> {
        (self.state == ReflexState::Pending).then_some(self.next_send)
    }

    /// A datagram that arrived at [`Reflex::local`]. Returns true when it came from the
    /// STUN server, so the caller does not pass it on.
    pub fn handle_input(&mut self, now: Instant, from: SocketAddr, bytes: &[u8]) -> bool {
        if from != self.server {
            return false;
        }
        if self.state != ReflexState::Pending {
            return true;
        }
        let Ok(message) = Message::from_bytes(bytes) else {
            return true;
        };
        if !message.has_method(BINDING)
            || !message.has_class(MessageClass::Success)
            || message.transaction_id() != self.transaction
        {
            return true;
        }
        if let Ok(mapped) = message.attribute::<XorMappedAddress>() {
            // The round trip of the last request is an upper bound when an earlier
            // copy was answered; the first try is the usual case.
            let sent = self.last_sent.or(self.first_sent).unwrap_or(now);
            let addr = mapped.addr(self.transaction);
            // The same filter as remote candidates: an address that would point the
            // other end at its own loopback, a link, or nowhere is never offered.
            self.state = if crate::transport::refused_candidate_ip(addr.ip()) {
                ReflexState::Failed
            } else {
                ReflexState::Mapped {
                    addr,
                    rtt: now.saturating_duration_since(sent),
                }
            };
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use turn_client_proto::stun::types::message::MessageWriteExt;

    fn answer(request: &[u8], seen: SocketAddr) -> Vec<u8> {
        let request = Message::from_bytes(request).unwrap();
        let mut reply = Message::builder_success(&request, MessageWriteVec::new());
        reply
            .add_attribute(&XorMappedAddress::new(seen, request.transaction_id()))
            .unwrap();
        reply.finish()
    }

    #[test]
    fn learns_the_mapped_address_and_round_trip() {
        let t0 = Instant::now();
        let local: SocketAddr = "10.1.0.2:4000".parse().unwrap();
        let server: SocketAddr = "203.0.113.1:3478".parse().unwrap();
        let public: SocketAddr = "198.51.100.7:61000".parse().unwrap();
        let mut reflex = Reflex::new(local, server, t0);
        let request = reflex.poll_transmit(t0).unwrap();
        assert!(reflex.poll_transmit(t0).is_none());
        let later = t0 + Duration::from_millis(40);
        let other: SocketAddr = "203.0.113.9:3478".parse().unwrap();
        assert!(!reflex.handle_input(later, other, &answer(&request, public)));
        assert!(reflex.handle_input(later, server, b"not stun"));
        assert!(reflex.handle_input(later, server, &answer(&request, public)));
        assert_eq!(
            reflex.state(),
            ReflexState::Mapped {
                addr: public,
                rtt: Duration::from_millis(40)
            }
        );
    }

    #[test]
    fn refuses_a_mapped_address_no_candidate_may_name() {
        let t0 = Instant::now();
        let server: SocketAddr = "203.0.113.1:3478".parse().unwrap();
        for mapped in [
            "127.0.0.1:5000",
            "169.254.1.1:5000",
            "0.0.0.0:5000",
            "224.0.0.1:5000",
            "[::1]:5000",
            "[fe80::1]:5000",
        ] {
            let mut reflex = Reflex::new("10.1.0.2:4000".parse().unwrap(), server, t0);
            let request = reflex.poll_transmit(t0).unwrap();
            assert!(reflex.handle_input(t0, server, &answer(&request, mapped.parse().unwrap())));
            assert_eq!(reflex.state(), ReflexState::Failed, "{mapped}");
            assert!(reflex.poll_transmit(t0 + Duration::from_secs(1)).is_none());
        }
    }

    #[test]
    fn gives_up_after_its_tries() {
        let t0 = Instant::now();
        let mut reflex = Reflex::new(
            "10.1.0.2:4000".parse().unwrap(),
            "203.0.113.1:3478".parse().unwrap(),
            t0,
        );
        let mut now = t0;
        let mut sent = 0;
        while let Some(at) = reflex.poll_timeout() {
            now = now.max(at);
            sent += usize::from(reflex.poll_transmit(now).is_some());
        }
        assert_eq!(sent, TRIES as usize);
        assert_eq!(reflex.state(), ReflexState::Failed);
        assert_eq!(now - t0, Duration::from_millis(3750));
    }
}
