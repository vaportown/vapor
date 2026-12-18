// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One read-only WebRTC connection over an already connected local UDP socket
//! or an independently authenticated, explicitly selected paired carrier.
//! The caller chooses the peer before signaling. Neither SDP nor a data-channel
//! message can select another address. Opening, consent and revocation remain
//! with the Apple endpoints. Dropping this value closes its socket.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};
use vapor_view::peer::{Peer, PeerEvent, PeerOutput, Role};
use vapor_view::wire::{
    Answer, AnswerBody, MAX_PAYLOAD_BYTES, MAX_SDP_BYTES, MAX_SDP_LINES, Sdp, fingerprint_digest,
};

const MAX_DATA: usize = 12 * 1024;
pub(crate) const MAX_PICTURE: usize = 2 * 1024 * 1024;

#[derive(PartialEq)]
enum Stage {
    New,
    Offered,
    Connecting,
    Ready,
}

enum Path {
    Loopback(UdpSocket),
    #[cfg(feature = "paired-watch")]
    Paired {
        awaiting_input: bool,
    },
}

pub(crate) struct Watch {
    peer: Peer,
    role: Role,
    path: Path,
    local: SocketAddr,
    remote: SocketAddr,
    stage: Stage,
    deadline: Instant,
}

impl Watch {
    pub(crate) fn new(socket: UdpSocket, role: Role) -> Option<Self> {
        let local = socket.local_addr().ok()?;
        let remote = socket.peer_addr().ok()?;
        if local == remote
            || [local, remote]
                .iter()
                .any(|a| a.ip() != Ipv4Addr::LOCALHOST || a.port() == 0)
        {
            return None;
        }
        socket.set_nonblocking(true).ok()?;
        Self::with_path(Path::Loopback(socket), local, remote, role)
    }

    /// Synthetic endpoints exist only inside the ICE state machine. There
    /// is no OS socket, DNS lookup or peer-specified route on this path.
    #[cfg(feature = "paired-watch")]
    pub(crate) fn paired(role: Role) -> Option<Self> {
        let host = (Ipv4Addr::LOCALHOST, 41001).into();
        let viewer = (Ipv4Addr::LOCALHOST, 41002).into();
        let (local, remote) = match role {
            Role::Host => (host, viewer),
            Role::Viewer => (viewer, host),
        };
        Self::with_path(
            Path::Paired {
                awaiting_input: false,
            },
            local,
            remote,
            role,
        )
    }

    fn with_path(path: Path, local: SocketAddr, remote: SocketAddr, role: Role) -> Option<Self> {
        let now = Instant::now();
        let mut peer = vapor_os::watch::peer(role, now)?;
        peer.add_host_candidate(local).ok()?;
        Some(Self {
            peer,
            role,
            path,
            local,
            remote,
            stage: Stage::New,
            deadline: now + Duration::from_secs(120),
        })
    }

    fn remote_digest(&self, description: &Sdp) -> Option<[u8; 32]> {
        let sdp = &description.0;
        if sdp.len() > MAX_SDP_BYTES || sdp.split('\n').count() > MAX_SDP_LINES {
            return None;
        }
        let mut seen = false;
        for candidate in sdp.lines().filter(|line| line.starts_with("a=candidate:")) {
            let parts = candidate.split_ascii_whitespace().collect::<Vec<_>>();
            if parts.len() < 8
                || !parts[2].eq_ignore_ascii_case("udp")
                || parts[4] != "127.0.0.1"
                || parts[5].parse::<u16>().ok()? != self.remote.port()
                || parts[6..8] != ["typ", "host"]
            {
                return None;
            }
            seen = true;
        }
        seen.then(|| fingerprint_digest(sdp).ok()).flatten()
    }

    /// Each exchange either advances the current connection or ends it.
    pub(crate) fn step(&mut self, operation: u8, input: &[u8]) -> Option<Vec<u8>> {
        if Instant::now() >= self.deadline {
            return None;
        }
        // One idle poll permits at most one incoming packet. Any intervening
        // operation consumes that permission. Never queue datagrams in Rust.
        #[cfg(feature = "paired-watch")]
        if let Path::Paired { awaiting_input } = &mut self.path {
            let permitted = std::mem::take(awaiting_input);
            if operation == 7 {
                if !permitted || !(1..2048).contains(&input.len()) {
                    return None;
                }
                self.peer
                    .receive(Instant::now(), self.remote, self.local, input)
                    .ok()?;
                return Some(Vec::new());
            }
        }
        match operation {
            1 if self.role == Role::Viewer && self.stage == Stage::New && input.is_empty() => {
                let offer = self.peer.offer().ok()?;
                self.stage = Stage::Offered;
                let mut out = self.peer.fingerprint_digest()?.to_vec();
                out.extend_from_slice(offer.0.as_bytes());
                Some(out)
            }
            2 if self.role == Role::Host
                && self.stage == Stage::New
                && input.len() <= MAX_SDP_BYTES =>
            {
                let offer = Sdp(std::str::from_utf8(input).ok()?.to_owned());
                let mut out = self.remote_digest(&offer)?.to_vec();
                let answer = self.peer.accept_offer(&offer).ok()?;
                out.extend_from_slice(&self.peer.fingerprint_digest()?);
                out.extend_from_slice(answer.0.as_bytes());
                self.stage = Stage::Connecting;
                Some(out)
            }
            3 if self.stage == Stage::Offered && input.len() <= MAX_PAYLOAD_BYTES => {
                // Parse exactly the signed payload. Refuse ambiguous required fields,
                // ICE restarts and any additional TURN authority on this local route.
                let Answer {
                    seq: 1,
                    body:
                        AnswerBody::Open {
                            answer, turn: None, ..
                        },
                    ..
                } = serde_json::from_slice(input).ok()?
                else {
                    return None;
                };
                let mut out = self.peer.fingerprint_digest()?.to_vec();
                out.extend_from_slice(&self.remote_digest(&answer)?);
                self.peer.accept_answer(&answer).ok()?;
                self.stage = Stage::Connecting;
                Some(out)
            }
            4 if matches!(self.stage, Stage::Connecting | Stage::Ready) && input.is_empty() => {
                self.poll()
            }
            5 if self.ready() && (1..=MAX_DATA).contains(&input.len()) => {
                self.peer.send_data(input).ok()?.then(Vec::new)
            }
            6 if self.role == Role::Host
                && self.ready()
                && (6..=MAX_PICTURE).contains(&input.len()) =>
            {
                let picture = self.peer.send_frame_with_id(Instant::now(), input).ok()?;
                Some(picture.rtp_timestamp().to_be_bytes().to_vec())
            }
            _ => None,
        }
    }

    fn ready(&self) -> bool {
        self.stage == Stage::Ready && self.peer.is_connected()
    }

    fn poll(&mut self) -> Option<Vec<u8>> {
        let mut packet = [0; 2048];
        // Bound work even when the socket stays readable. The Swift owner
        // checks the original visit and both deadlines between calls.
        for _ in 0..96 {
            let (output, picture) = self.peer.poll_with_picture_id().ok()?;
            match output {
                PeerOutput::Transmit { from, to, bytes } => {
                    if from != self.local || to != self.remote {
                        return None;
                    }
                    match &self.path {
                        Path::Loopback(socket) => {
                            if socket.send(&bytes).ok()? != bytes.len() {
                                return None;
                            }
                        }
                        #[cfg(feature = "paired-watch")]
                        Path::Paired { .. } => {
                            if !(1..2048).contains(&bytes.len()) {
                                return None;
                            }
                            let mut result = vec![4];
                            result.extend_from_slice(&bytes);
                            return Some(result);
                        }
                    }
                }
                PeerOutput::Timeout(at) => {
                    match &self.path {
                        Path::Loopback(socket) => match socket.recv(&mut packet) {
                            Ok(n) if n > 0 && n < packet.len() => {
                                self.peer
                                    .receive(Instant::now(), self.remote, self.local, &packet[..n])
                                    .ok()?;
                                continue;
                            }
                            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                            _ => return None,
                        },
                        #[cfg(feature = "paired-watch")]
                        Path::Paired { .. } => {}
                    }
                    let now = Instant::now();
                    if now < at {
                        #[cfg(feature = "paired-watch")]
                        if let Path::Paired { awaiting_input } = &mut self.path {
                            *awaiting_input = true;
                            return Some(vec![5]);
                        }
                        return Some(vec![0]);
                    }
                    self.peer.timeout(now).ok()?;
                }
                PeerOutput::Event(event) => match event {
                    PeerEvent::Connected | PeerEvent::Stats { .. } => {}
                    PeerEvent::ChannelOpen
                        if self.stage == Stage::Connecting && self.peer.is_connected() =>
                    {
                        self.stage = Stage::Ready;
                        return Some(vec![1]);
                    }
                    PeerEvent::Data(bytes)
                        if self.ready() && (1..=MAX_DATA).contains(&bytes.len()) =>
                    {
                        let mut result = vec![2];
                        result.extend_from_slice(&bytes);
                        return Some(result);
                    }
                    PeerEvent::Frame {
                        bytes,
                        network_time,
                    } if self.ready()
                        && self.role == Role::Viewer
                        && (6..=MAX_PICTURE).contains(&bytes.len()) =>
                    {
                        let age = Instant::now().checked_duration_since(network_time)?;
                        if age >= Duration::from_secs(3) {
                            return None;
                        }
                        let mut result = vec![3];
                        result.extend_from_slice(&picture?.rtp_timestamp().to_be_bytes());
                        result
                            .extend_from_slice(&u64::try_from(age.as_nanos()).ok()?.to_be_bytes());
                        result.extend_from_slice(&bytes);
                        return Some(result);
                    }
                    _ => return None,
                },
            }
        }
        Some(vec![0])
    }
}

#[cfg(all(test, feature = "paired-watch"))]
mod paired_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn socket() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
    }

    pub(super) fn endpoints() -> (Watch, Watch) {
        let local = socket();
        let remote = socket();
        local.connect(remote.local_addr().unwrap()).unwrap();
        remote.connect(local.local_addr().unwrap()).unwrap();
        (
            Watch::new(local, Role::Viewer).unwrap(),
            Watch::new(remote, Role::Host).unwrap(),
        )
    }

    pub(super) fn negotiate(viewer: &mut Watch, host: &mut Watch) -> Vec<u8> {
        negotiate_with_key(viewer, host, b"abc")
    }

    pub(super) fn negotiate_with_key(viewer: &mut Watch, host: &mut Watch, key: &[u8]) -> Vec<u8> {
        let offer = viewer.step(1, &[]).unwrap();
        let answer = host.step(2, &offer[32..]).unwrap();
        assert_eq!(offer[..32], answer[..32]);
        assert_ne!(answer[..32], answer[32..64]);
        let payload = serde_json::to_vec(&json!({
            "view": "v7", "seq": 1,
            "body": {
                "kind": "open", "answer": std::str::from_utf8(&answer[64..]).unwrap(),
                "host_view_key": vapor_view::wire::B64(key.to_vec()),
                "limits": {"idle_ms": 8000, "absolute_ms": 120000}
            }
        }))
        .unwrap();
        assert_eq!(viewer.step(3, &payload).unwrap(), answer[..64]);
        payload
    }

    #[test]
    fn rejects_unconnected_socket_and_other_endpoints_before_ice() {
        assert!(Watch::new(socket(), Role::Viewer).is_none());
        if !vapor_os::watch::SUPPORTED {
            let local = socket();
            local.connect(socket().local_addr().unwrap()).unwrap();
            assert!(Watch::new(local, Role::Viewer).is_none());
            return;
        }
        let (mut viewer, _) = endpoints();
        let (_, mut host) = endpoints();
        let offer = viewer.step(1, &[]).unwrap();
        assert!(host.step(2, &offer[32..]).is_none());
        assert!(viewer.step(1, &[]).is_none());
        assert!(viewer.step(5, b"hello").is_none());
    }

    #[test]
    fn private_udp_uses_both_channel_directions_and_correlates_video() {
        if !vapor_os::watch::SUPPORTED {
            return;
        }
        let (mut viewer, mut host) = endpoints();
        let payload = negotiate(&mut viewer, &mut host);
        assert!(viewer.step(3, &payload).is_none());
        let until = Instant::now() + Duration::from_secs(4);
        let mut tick = None;
        let mut acknowledged = false;
        let mut received = false;
        let picture = [0, 0, 0, 1, 0x65, 1, 2, 3, 0x80];
        while Instant::now() < until && !(received && acknowledged) {
            let a = viewer.poll().unwrap();
            let b = host.poll().unwrap();
            match a[0] {
                1 => {
                    viewer.step(5, b"nonce").unwrap();
                }
                2 => {
                    assert_eq!(&a[1..], b"pulse");
                    acknowledged = true;
                }
                3 => {
                    assert_eq!(Some(a[1..5].to_vec()), tick);
                    assert_eq!(a[13..], picture);
                    received = true;
                }
                _ => {}
            }
            if b[0] == 2 {
                assert_eq!(&b[1..], b"nonce");
                host.step(5, b"pulse").unwrap();
                tick = host.step(6, &picture);
                assert!(tick.is_some());
            }
            std::thread::yield_now();
        }
        assert!(received && acknowledged);
        assert!(viewer.step(6, &picture).is_none());
    }
}
