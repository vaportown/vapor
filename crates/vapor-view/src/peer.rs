//! The WebRTC peer of a view: `str0m` with the Apple crypto provider.
//!
//! The viewer makes the offer: one receive-only video section and one data channel.
//! The host answers and sends H.264 access units the browser encoded. `str0m` is
//! sans-I/O, so the peer takes datagrams and time and returns datagrams, events,
//! and its next deadline.

use crate::wire::{Sdp, fingerprint_digest};
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use str0m::bwe::Bitrate;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

/// The label of the view's data channel.
pub const CHANNEL_LABEL: &str = "view";
/// The bitrate congestion control starts from.
pub const START_BITRATE_BPS: u64 = 3_000_000;

/// Which end of the view this peer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Viewer,
    Host,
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

/// One end of a view's peer connection.
pub struct Peer {
    rtc: Rtc,
    role: Role,
    video: Option<Mid>,
    channel: Option<ChannelId>,
    pending: Option<SdpPendingOffer>,
    local_sdp: Option<Sdp>,
    started: Instant,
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
    pub fn new(role: Role, now: Instant) -> Self {
        let rtc = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m_apple_crypto::default_provider()))
            .clear_codecs()
            .enable_h264(true)
            .enable_bwe(Some(Bitrate::bps(START_BITRATE_BPS)))
            .build(now);
        Self {
            rtc,
            role,
            video: None,
            channel: None,
            pending: None,
            local_sdp: None,
            started: now,
        }
    }

    /// Offer candidates on a local UDP socket address.
    pub fn add_host_candidate(&mut self, addr: SocketAddr) -> Result<(), PeerError> {
        let candidate = Candidate::host(addr, "udp").map_err(|_| PeerError::State)?;
        self.rtc
            .add_local_candidate(candidate)
            .ok_or(PeerError::State)?;
        Ok(())
    }

    /// Offer a TURN relayed address. `local` is the address the TURN client sends
    /// from; transmits from `relayed` must go through that client.
    pub fn add_relayed_candidate(
        &mut self,
        relayed: SocketAddr,
        local: SocketAddr,
    ) -> Result<(), PeerError> {
        let candidate = Candidate::relayed(relayed, local, "udp").map_err(|_| PeerError::State)?;
        self.rtc
            .add_local_candidate(candidate)
            .ok_or(PeerError::State)?;
        Ok(())
    }

    /// The viewer's offer: receive video, one data channel, every candidate added.
    pub fn offer(&mut self) -> Result<Sdp, PeerError> {
        if self.role != Role::Viewer || self.pending.is_some() {
            return Err(PeerError::State);
        }
        let mut change = self.rtc.sdp_api();
        let mid = change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let channel = change.add_channel(CHANNEL_LABEL.to_string());
        let (offer, pending) = change.apply().ok_or(PeerError::State)?;
        self.video = Some(mid);
        self.channel = Some(channel);
        self.pending = Some(pending);
        let sdp = Sdp(offer.to_sdp_string());
        self.local_sdp = Some(sdp.clone());
        Ok(sdp)
    }

    /// The host's answer to a viewer's offer.
    pub fn accept_offer(&mut self, offer: &Sdp) -> Result<Sdp, PeerError> {
        if self.role != Role::Host {
            return Err(PeerError::State);
        }
        let offer = SdpOffer::from_sdp_string(&offer.0).map_err(|_| PeerError::Sdp)?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|_| PeerError::Sdp)?;
        let sdp = Sdp(answer.to_sdp_string());
        self.local_sdp = Some(sdp.clone());
        Ok(sdp)
    }

    /// The viewer takes the host's answer.
    pub fn accept_answer(&mut self, answer: &Sdp) -> Result<(), PeerError> {
        let pending = self.pending.take().ok_or(PeerError::State)?;
        let answer = SdpAnswer::from_sdp_string(&answer.0).map_err(|_| PeerError::Sdp)?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|_| PeerError::Sdp)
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
        loop {
            let output = self.rtc.poll_output().map_err(|_| PeerError::Rtc)?;
            let event = match output {
                Output::Timeout(at) => return Ok(PeerOutput::Timeout(at)),
                Output::Transmit(t) => {
                    return Ok(PeerOutput::Transmit {
                        from: t.source,
                        to: t.destination,
                        bytes: t.contents.to_vec(),
                    });
                }
                Output::Event(event) => event,
            };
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
                Event::MediaData(data) => Some(PeerEvent::Frame {
                    bytes: data.data.to_vec(),
                    network_time: data.network_time,
                }),
                _ => None,
            };
            if let Some(event) = mapped {
                return Ok(PeerOutput::Event(event));
            }
        }
    }

    /// The host sends one H.264 access unit in Annex B form.
    pub fn send_frame(&mut self, now: Instant, access_unit: &[u8]) -> Result<(), PeerError> {
        let mid = self.video.ok_or(PeerError::State)?;
        let elapsed = now.saturating_duration_since(self.started);
        let rtp_time = MediaTime::from_90khz(
            u64::try_from(elapsed.as_micros() * 90 / 1000).unwrap_or(u64::MAX),
        );
        let writer = self.rtc.writer(mid).ok_or(PeerError::State)?;
        let pt = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::H264)
            .map(|p| p.pt())
            .ok_or(PeerError::State)?;
        writer
            .write(pt, now, rtp_time, access_unit.to_vec())
            .map_err(|_| PeerError::Rtc)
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
