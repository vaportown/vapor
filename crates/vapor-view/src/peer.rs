// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The WebRTC peer of a view, on `str0m`.
//!
//! The viewer makes the offer: one receive-only video section and one data channel.
//! The host answers and sends H.264 access units the browser encoded. A later offer
//! from the viewer is an ICE restart on the same session: the media, the channel,
//! and the DTLS keys stay, and the candidates change. `str0m` is sans-I/O, so the
//! peer takes datagrams and time and returns datagrams, events, and its next
//! deadline.
//!
//! The caller supplies the crypto provider for DTLS and SRTP. The apps ship
//! [`apple_crypto`], on the system frameworks; tests on other targets use a
//! provider from their dev-dependencies.

use crate::wire::{Sdp, fingerprint_digest};
use sha2::{Digest, Sha256};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::bwe::Bitrate;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::crypto::CryptoProvider;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

/// The label of the view's data channel.
pub const CHANNEL_LABEL: &str = "view";
/// The bitrate congestion control starts from.
pub const START_BITRATE_BPS: u64 = 3_000_000;
/// How often the peer reports loss and round trip.
pub const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// DTLS and SRTP on CryptoKit, CommonCrypto, and Security: the provider the apps ship.
#[cfg(target_vendor = "apple")]
pub fn apple_crypto() -> Arc<CryptoProvider> {
    Arc::new(str0m_apple_crypto::default_provider())
}

/// Which end of the view this peer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Viewer,
    Host,
}

/// An H.264 access unit in one connection's short-lived receive window.
///
/// Equality includes the original offer and answer fingerprints. ICE restarts
/// keep that scope. Discard outstanding IDs on replacement or a new view epoch.
/// This is a correlation key, never evidence of identity, authority or delivery.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PictureId {
    connection: [u8; 32],
    timestamp: u32,
}

impl PictureId {
    fn new(connection: [u8; 32], time: MediaTime) -> Self {
        // The receiver may extend the RTP clock across a wrap. Only the low
        // 32 bits travel in the packet, including zero at the wrap itself.
        Self {
            connection,
            timestamp: time.numer() as u32,
        }
    }

    /// The wire value for metadata already bound to this connection and view
    /// epoch. It wraps every 2^32 ticks at 90 kHz. Match only by equality in
    /// a bounded window and expire unmatched pictures and metadata promptly.
    pub fn rtp_timestamp(self) -> u32 {
        self.timestamp
    }
}

impl fmt::Debug for PictureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PictureId")
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Something the peer reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerEvent {
    /// ICE and DTLS are up.
    Connected,
    /// ICE lost every pair.
    Disconnected,
    /// The data channel opened.
    ChannelOpen,
    /// One whole access unit arrived (viewer).
    Frame {
        bytes: Vec<u8>,
        network_time: Instant,
    },
    /// One data channel message arrived.
    Data(Vec<u8>),
    /// The link over the last interval: received media lost, in thousandths, and the
    /// round trip of the selected pair, when known.
    Stats {
        loss_permille: Option<u16>,
        rtt: Option<Duration>,
    },
}

/// What the caller does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerOutput {
    /// Send `bytes` from the local candidate address `from` to `to` over UDP.
    Transmit {
        from: SocketAddr,
        to: SocketAddr,
        bytes: Vec<u8>,
    },
    Event(PeerEvent),
    /// Nothing more until this time or the next input.
    Timeout(Instant),
}

/// A peer failure. It names the step and never carries a session description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerError {
    /// The remote session description could not be read or accepted.
    Sdp,
    /// The call does not fit the peer's role or state.
    State,
    /// `str0m` refused an input or a write.
    Rtc,
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sdp => "the remote session description was refused",
            Self::State => "the peer is not in a state for this call",
            Self::Rtc => "the WebRTC stack refused the input",
        })
    }
}

impl std::error::Error for PeerError {}

/// The kind of a local candidate this peer offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LocalKind {
    Host,
    Reflexive,
    Relayed,
}

/// One end of a view's peer connection.
pub struct Peer {
    rtc: Rtc,
    role: Role,
    video: Option<Mid>,
    channel: Option<ChannelId>,
    pending: Option<SdpPendingOffer>,
    negotiated: bool,
    /// Local candidates on offer: kind, address, base, and the candidate itself.
    local: Vec<(LocalKind, SocketAddr, SocketAddr, Candidate)>,
    local_sdp: Option<Sdp>,
    started: Instant,
    picture_scope: Option<[u8; 32]>,
    next_picture_tick: u64,
}

impl fmt::Debug for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Peer")
            .field("role", &self.role)
            .field("connected", &self.rtc.is_connected())
            .finish_non_exhaustive()
    }
}

impl Peer {
    pub fn new(role: Role, now: Instant, crypto: Arc<CryptoProvider>) -> Self {
        let rtc = Rtc::builder()
            .set_crypto_provider(crypto)
            .clear_codecs()
            .enable_h264(true)
            .enable_bwe(Some(Bitrate::bps(START_BITRATE_BPS)))
            .set_stats_interval(Some(STATS_INTERVAL))
            .build(now);
        Self {
            rtc,
            role,
            video: None,
            channel: None,
            pending: None,
            negotiated: false,
            local: Vec::new(),
            local_sdp: None,
            started: now,
            picture_scope: None,
            next_picture_tick: 0,
        }
    }

    fn add(
        &mut self,
        kind: LocalKind,
        base: SocketAddr,
        candidate: Candidate,
    ) -> Result<(), PeerError> {
        let addr = candidate.addr();
        if self
            .local
            .iter()
            .any(|(k, a, b, _)| *k == kind && *a == addr && *b == base)
        {
            return Ok(());
        }
        let added = self
            .rtc
            .add_local_candidate(candidate)
            .ok_or(PeerError::State)?
            .clone();
        self.local.push((kind, addr, base, added));
        Ok(())
    }

    /// Offer candidates on a local UDP socket address.
    pub fn add_host_candidate(&mut self, addr: SocketAddr) -> Result<(), PeerError> {
        let candidate = Candidate::host(addr, "udp").map_err(|_| PeerError::State)?;
        self.add(LocalKind::Host, addr, candidate)
    }

    /// Offer the public address a STUN server saw for the local socket `base`.
    pub fn add_reflexive_candidate(
        &mut self,
        addr: SocketAddr,
        base: SocketAddr,
    ) -> Result<(), PeerError> {
        let candidate =
            Candidate::server_reflexive(addr, base, "udp").map_err(|_| PeerError::State)?;
        self.add(LocalKind::Reflexive, base, candidate)
    }

    /// Offer a TURN relayed address. `local` is the address the TURN client sends
    /// from; transmits from `relayed` must go through that client.
    pub fn add_relayed_candidate(
        &mut self,
        relayed: SocketAddr,
        local: SocketAddr,
    ) -> Result<(), PeerError> {
        let candidate = Candidate::relayed(relayed, local, "udp").map_err(|_| PeerError::State)?;
        self.add(LocalKind::Relayed, local, candidate)
    }

    /// Stop offering and using every local candidate for which `drop` holds.
    pub fn remove_candidates(&mut self, mut drop: impl FnMut(LocalKind, SocketAddr) -> bool) {
        let mut kept = Vec::new();
        for entry in std::mem::take(&mut self.local) {
            if drop(entry.0, entry.1) {
                self.rtc.direct_api().invalidate_candidate(&entry.3);
            } else {
                kept.push(entry);
            }
        }
        self.local = kept;
    }

    /// The local candidates on offer.
    pub fn local_candidates(&self) -> impl Iterator<Item = (LocalKind, SocketAddr)> + '_ {
        self.local.iter().map(|(k, a, _, _)| (*k, *a))
    }

    /// The viewer's offer. The first one adds receive-only video and the data
    /// channel; every later one restarts ICE with the candidates now on offer.
    pub fn offer(&mut self) -> Result<Sdp, PeerError> {
        if self.role != Role::Viewer {
            return Err(PeerError::State);
        }
        // An unanswered offer is replaced by the new one.
        self.pending = None;
        let mut change = self.rtc.sdp_api();
        if self.negotiated {
            change.ice_restart(true);
        } else {
            // MediaAdded announces the remote side's additions. The viewer
            // creates this section locally and must remember its own mid.
            self.video =
                Some(change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
            change.add_channel(CHANNEL_LABEL.to_string());
        }
        let (offer, pending) = change.apply().ok_or(PeerError::State)?;
        self.pending = Some(pending);
        let sdp = Sdp(offer.to_sdp_string());
        self.local_sdp = Some(sdp.clone());
        Ok(sdp)
    }

    /// The host's answer to a viewer's offer, the first or a restart.
    pub fn accept_offer(&mut self, offer: &Sdp) -> Result<Sdp, PeerError> {
        if self.role != Role::Host {
            return Err(PeerError::State);
        }
        let parsed = SdpOffer::from_sdp_string(&offer.0).map_err(|_| PeerError::Sdp)?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(parsed)
            .map_err(|_| PeerError::Sdp)?;
        let sdp = Sdp(answer.to_sdp_string());
        self.local_sdp = Some(sdp.clone());
        self.accepted(offer);
        Ok(sdp)
    }

    /// The viewer takes the host's answer.
    pub fn accept_answer(&mut self, answer: &Sdp) -> Result<(), PeerError> {
        let pending = self.pending.take().ok_or(PeerError::State)?;
        let parsed = SdpAnswer::from_sdp_string(&answer.0).map_err(|_| PeerError::Sdp)?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, parsed)
            .map_err(|_| PeerError::Sdp)?;
        self.accepted(answer);
        Ok(())
    }

    fn accepted(&mut self, remote: &Sdp) {
        if self.negotiated {
            // Changing candidates keeps the original media and DTLS session.
            return;
        }
        self.negotiated = true;
        if let (Some(local), Ok(other)) = (self.fingerprint_digest(), fingerprint_digest(&remote.0))
        {
            let (offer, answer) = match self.role {
                Role::Viewer => (local, other),
                Role::Host => (other, local),
            };
            self.picture_scope = Some(
                Sha256::new()
                    .chain_update(offer)
                    .chain_update(answer)
                    .finalize()
                    .into(),
            );
        }
    }

    /// [`fingerprint_digest`] of this peer's own session description.
    pub fn fingerprint_digest(&self) -> Option<[u8; 32]> {
        self.local_sdp
            .as_ref()
            .and_then(|s| fingerprint_digest(&s.0).ok())
    }

    /// A UDP datagram that arrived at the local address `to` from `from`.
    pub fn receive(
        &mut self,
        now: Instant,
        from: SocketAddr,
        to: SocketAddr,
        bytes: &[u8],
    ) -> Result<(), PeerError> {
        let contents = bytes.try_into().map_err(|_| PeerError::Rtc)?;
        let receive = Receive {
            proto: Protocol::Udp,
            source: from,
            destination: to,
            contents,
        };
        self.rtc
            .handle_input(Input::Receive(now, receive))
            .map_err(|_| PeerError::Rtc)
    }

    /// Advance timers to `now`.
    pub fn timeout(&mut self, now: Instant) -> Result<(), PeerError> {
        self.rtc
            .handle_input(Input::Timeout(now))
            .map_err(|_| PeerError::Rtc)
    }

    /// The next output. Call until it returns [`PeerOutput::Timeout`] after every input.
    pub fn poll(&mut self) -> Result<PeerOutput, PeerError> {
        self.poll_with_picture_id().map(|(output, _)| output)
    }

    /// Like [`Self::poll`], returning the matching ID alongside each [`PeerEvent::Frame`]
    /// from the negotiated H.264 stream. Other outputs and unbound media carry
    /// no ID. Never infer a missing ID from arrival time or the preceding frame.
    pub fn poll_with_picture_id(&mut self) -> Result<(PeerOutput, Option<PictureId>), PeerError> {
        loop {
            let output = self.rtc.poll_output().map_err(|_| PeerError::Rtc)?;
            let event = match output {
                Output::Timeout(at) => return Ok((PeerOutput::Timeout(at), None)),
                Output::Transmit(t) => {
                    return Ok((
                        PeerOutput::Transmit {
                            from: t.source,
                            to: t.destination,
                            bytes: t.contents.to_vec(),
                        },
                        None,
                    ));
                }
                Output::Event(event) => event,
            };
            let mut picture = None;
            let mapped = match event {
                Event::Connected => Some(PeerEvent::Connected),
                Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                    Some(PeerEvent::Disconnected)
                }
                Event::MediaAdded(added) if added.kind == MediaKind::Video => {
                    self.video = Some(added.mid);
                    None
                }
                Event::ChannelOpen(id, _) => {
                    self.channel = Some(id);
                    Some(PeerEvent::ChannelOpen)
                }
                Event::ChannelData(data) if Some(data.id) == self.channel => {
                    Some(PeerEvent::Data(data.data.to_vec()))
                }
                Event::MediaData(data) => {
                    if self.role == Role::Viewer
                        && self.video == Some(data.mid)
                        && data.params.spec().codec == Codec::H264
                        && data.time.denom() == 90_000
                    {
                        picture = self
                            .picture_scope
                            .map(|scope| PictureId::new(scope, data.time));
                    }
                    Some(PeerEvent::Frame {
                        bytes: data.data.to_vec(),
                        network_time: data.network_time,
                    })
                }
                Event::PeerStats(stats) => Some(PeerEvent::Stats {
                    loss_permille: stats
                        .ingress_loss_fraction
                        .map(|f| (f.clamp(0.0, 1.0) * 1000.0) as u16),
                    rtt: stats
                        .selected_candidate_pair
                        .and_then(|p| p.current_round_trip_time)
                        .or(stats.rtt),
                }),
                _ => None,
            };
            if let Some(event) = mapped {
                return Ok((PeerOutput::Event(event), picture));
            }
        }
    }

    /// The host sends one H.264 access unit in Annex B form.
    pub fn send_frame(&mut self, now: Instant, access_unit: &[u8]) -> Result<(), PeerError> {
        self.write_frame(now, access_unit).map(|_| ())
    }

    /// Submit one Annex B access unit and return its [`PictureId`]. A successful
    /// write can still be dropped in transit. Drain [`Self::poll_with_picture_id`]
    /// or [`Self::poll`] as usual after each write.
    pub fn send_frame_with_id(
        &mut self,
        now: Instant,
        access_unit: &[u8],
    ) -> Result<PictureId, PeerError> {
        let scope = self.picture_scope.ok_or(PeerError::State)?;
        self.write_frame(now, access_unit)
            .map(|time| PictureId::new(scope, time))
    }

    fn write_frame(&mut self, now: Instant, access_unit: &[u8]) -> Result<MediaTime, PeerError> {
        if self.role != Role::Host {
            return Err(PeerError::State);
        }
        let mid = self.video.ok_or(PeerError::State)?;
        let elapsed = now.saturating_duration_since(self.started);
        let ticks = u64::try_from(elapsed.as_nanos() * 90_000 / 1_000_000_000)
            .map_err(|_| PeerError::State)?;
        // Different pictures, even with identical bytes and capture instants,
        // need distinct ticks. Keep the full clock until RTP packetization.
        let ticks = ticks.max(self.next_picture_tick);
        let next = ticks.checked_add(1).ok_or(PeerError::State)?;
        let rtp_time = MediaTime::from_90khz(ticks);
        let writer = self.rtc.writer(mid).ok_or(PeerError::State)?;
        let pt = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
            .ok_or(PeerError::State)?;
        writer
            .write(pt, now, rtp_time, access_unit.to_vec())
            .map_err(|_| PeerError::Rtc)?;
        self.next_picture_tick = next;
        Ok(rtp_time)
    }

    /// Send one message on the data channel. Returns false when it is not open.
    pub fn send_data(&mut self, bytes: &[u8]) -> Result<bool, PeerError> {
        let Some(id) = self.channel else {
            return Ok(false);
        };
        let Some(mut channel) = self.rtc.channel(id) else {
            return Ok(false);
        };
        channel.write(true, bytes).map_err(|_| PeerError::Rtc)
    }

    pub fn is_connected(&self) -> bool {
        self.rtc.is_connected()
    }
}
