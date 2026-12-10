// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Frame headers, acknowledgements, and the sender's flow control.
//!
//! Every frame the host sends on the stills path or the data channel starts with a
//! [`Header`]. The viewer acknowledges each frame it shows with an [`Ack`] that says
//! how long the frame waited in the viewer, so the host can tell a slow viewer from a
//! slow network. [`FlowControl`] keeps the frames in flight within a window: when the
//! window is full the host drops delta frames, and the next frame it sends is a
//! keyframe, so the viewer never decodes against a frame it did not receive. A frame
//! never acknowledged leaves the window after a few network delays, so losing every
//! frame in flight cannot freeze the view.

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

pub const MAGIC: [u8; 3] = *b"VVF";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 20;
/// The largest frame a header may announce.
pub const MAX_FRAME_BYTES: u32 = 8 * 1024 * 1024;

const FLAG_KEYFRAME: u8 = 0x01;

/// A frame in flight this many network delays is taken as lost.
pub const EXPIRY_DELAYS: u32 = 4;
/// Bounds of the time a frame may stay in flight.
pub const MIN_EXPIRY: Duration = Duration::from_millis(500);
pub const MAX_EXPIRY: Duration = Duration::from_secs(5);
/// The expiry before any acknowledgement measured the network.
pub const FIRST_EXPIRY: Duration = Duration::from_secs(1);

/// What follows a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Frame,
    Still,
    Ack,
    /// A kind from a newer peer; skip its `len` bytes.
    Unknown(u8),
}

impl Kind {
    fn to_byte(self) -> u8 {
        match self {
            Self::Frame => 1,
            Self::Still => 2,
            Self::Ack => 3,
            Self::Unknown(b) => b,
        }
    }

    fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::Frame,
            2 => Self::Still,
            3 => Self::Ack,
            other => Self::Unknown(other),
        }
    }
}

/// The fixed header of every message: magic, version, kind, flags, generation,
/// sequence, and the length of what follows. Integers are big-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub keyframe: bool,
    /// Rises when the decoder resets; frames of an older generation are stale.
    pub generation: u32,
    pub seq: u32,
    pub len: u32,
}

/// A message that could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    Short,
    BadMagic,
    /// A version this end does not read.
    Version(u8),
    TooLarge,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short => f.write_str("the message is shorter than its header says"),
            Self::BadMagic => f.write_str("the message does not start with a view header"),
            Self::Version(v) => write!(f, "view header version {v} is not read here"),
            Self::TooLarge => f.write_str("the message announces more than the frame limit"),
        }
    }
}

impl std::error::Error for FrameError {}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[..3].copy_from_slice(&MAGIC);
        out[3] = VERSION;
        out[4] = self.kind.to_byte();
        out[5] = if self.keyframe { FLAG_KEYFRAME } else { 0 };
        out[8..12].copy_from_slice(&self.generation.to_be_bytes());
        out[12..16].copy_from_slice(&self.seq.to_be_bytes());
        out[16..20].copy_from_slice(&self.len.to_be_bytes());
        out
    }

    /// Read one message: its header and exactly `len` bytes of body.
    pub fn decode(bytes: &[u8]) -> Result<(Self, &[u8]), FrameError> {
        let head = bytes.get(..HEADER_LEN).ok_or(FrameError::Short)?;
        if head[..3] != MAGIC {
            return Err(FrameError::BadMagic);
        }
        if head[3] != VERSION {
            return Err(FrameError::Version(head[3]));
        }
        let word =
            |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let header = Self {
            kind: Kind::from_byte(head[4]),
            keyframe: head[5] & FLAG_KEYFRAME != 0,
            generation: word(8),
            seq: word(12),
            len: word(16),
        };
        if header.len > MAX_FRAME_BYTES {
            return Err(FrameError::TooLarge);
        }
        let end = HEADER_LEN + header.len as usize;
        let body = bytes.get(HEADER_LEN..end).ok_or(FrameError::Short)?;
        Ok((header, body))
    }
}

/// Frame a body under a header whose `len` is set from the body.
pub fn encode_message(
    kind: Kind,
    keyframe: bool,
    generation: u32,
    seq: u32,
    body: &[u8],
) -> Vec<u8> {
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let header = Header {
        kind,
        keyframe,
        generation,
        seq,
        len,
    };
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(body);
    out
}

/// The viewer's acknowledgement of one shown frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ack {
    pub generation: u32,
    pub seq: u32,
    /// How long the frame waited in the viewer between arrival and display.
    pub waited_ms: u32,
}

impl Ack {
    pub fn encode(&self) -> Vec<u8> {
        encode_message(
            Kind::Ack,
            false,
            self.generation,
            self.seq,
            &self.waited_ms.to_be_bytes(),
        )
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, FrameError> {
        let (header, body) = Header::decode(bytes)?;
        let waited: [u8; 4] = body.try_into().map_err(|_| FrameError::Short)?;
        if header.kind != Kind::Ack {
            return Err(FrameError::BadMagic);
        }
        Ok(Self {
            generation: header.generation,
            seq: header.seq,
            waited_ms: u32::from_be_bytes(waited),
        })
    }
}

/// Whether the sender may send a frame now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// Send the frame under this header.
    Send(Header),
    /// Drop the frame. When `keyframe_next` is set, the encoder must make the next
    /// frame a keyframe.
    Drop { keyframe_next: bool },
}

#[derive(Debug, Clone, Copy)]
struct InFlight {
    seq: u32,
    bytes: u32,
    sent: Instant,
}

/// The sender's window over frames that the viewer has not acknowledged.
#[derive(Debug, Clone)]
pub struct FlowControl {
    max_frames: usize,
    max_bytes: u64,
    generation: u32,
    next_seq: u32,
    in_flight: VecDeque<InFlight>,
    need_keyframe: bool,
    /// The lowest network delay seen in acknowledgements, without the viewer's wait.
    network_min: Option<Duration>,
    /// A smoothed network delay (7/8 old, 1/8 new), which sets the expiry.
    network_smooth: Option<Duration>,
}

impl FlowControl {
    pub fn new(max_frames: usize, max_bytes: u64) -> Self {
        Self {
            max_frames: max_frames.max(1),
            max_bytes,
            generation: 0,
            next_seq: 1,
            in_flight: VecDeque::new(),
            need_keyframe: true,
            network_min: None,
            network_smooth: None,
        }
    }

    /// How long a frame may stay in flight before it is taken as lost.
    pub fn expiry(&self) -> Duration {
        self.network_smooth
            .map_or(FIRST_EXPIRY, |d| d * EXPIRY_DELAYS)
            .clamp(MIN_EXPIRY, MAX_EXPIRY)
    }

    /// When the oldest frame in flight expires.
    pub fn poll_timeout(&self) -> Option<Instant> {
        self.in_flight.front().map(|f| f.sent + self.expiry())
    }

    /// Take frames in flight past their expiry as lost. The chain of deltas has a
    /// gap after a loss, so the next frame must be a keyframe. Returns how many
    /// frames expired.
    pub fn handle_timeout(&mut self, now: Instant) -> usize {
        let expiry = self.expiry();
        let before = self.in_flight.len();
        while self
            .in_flight
            .front()
            .is_some_and(|f| now.saturating_duration_since(f.sent) >= expiry)
        {
            self.in_flight.pop_front();
        }
        let expired = before - self.in_flight.len();
        if expired > 0 {
            self.need_keyframe = true;
        }
        expired
    }

    /// Ask to send a frame of `bytes` bytes.
    pub fn admit(&mut self, now: Instant, bytes: u32, keyframe: bool) -> Admit {
        self.handle_timeout(now);
        if self.need_keyframe && !keyframe {
            return Admit::Drop {
                keyframe_next: true,
            };
        }
        let held: u64 = self.in_flight.iter().map(|f| u64::from(f.bytes)).sum();
        let full = self.in_flight.len() >= self.max_frames
            || (!self.in_flight.is_empty() && held + u64::from(bytes) > self.max_bytes);
        if full {
            // A gap in the delta chain makes every later delta frame useless.
            self.need_keyframe = true;
            return Admit::Drop {
                keyframe_next: true,
            };
        }
        self.need_keyframe = false;
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.in_flight.push_back(InFlight {
            seq,
            bytes,
            sent: now,
        });
        Admit::Send(Header {
            kind: Kind::Frame,
            keyframe,
            generation: self.generation,
            seq,
            len: bytes,
        })
    }

    /// Take an acknowledgement. Frames up to and including its `seq` leave the window.
    /// Returns the network delay of the acknowledged frame, without the viewer's wait.
    /// An acknowledgement of a frame not yet sent, or of an older generation, changes
    /// nothing; one whose wait is as long as the whole round trip measures nothing.
    pub fn on_ack(&mut self, now: Instant, ack: Ack) -> Option<Duration> {
        let last_sent = self.next_seq.wrapping_sub(1);
        if ack.generation != self.generation || seq_after(ack.seq, last_sent) {
            return None;
        }
        let mut delay = None;
        while let Some(front) = self.in_flight.front().copied() {
            if seq_after(front.seq, ack.seq) {
                break;
            }
            self.in_flight.pop_front();
            let total = now.saturating_duration_since(front.sent);
            let waited = Duration::from_millis(u64::from(ack.waited_ms));
            if front.seq == ack.seq && waited < total {
                let network = total - waited;
                self.network_min = Some(self.network_min.map_or(network, |m| m.min(network)));
                self.network_smooth = Some(
                    self.network_smooth
                        .map_or(network, |s| (s * 7 + network) / 8),
                );
                delay = Some(network);
            }
        }
        delay
    }

    /// The decoder reset: start a new generation that begins with a keyframe.
    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight.clear();
        self.need_keyframe = true;
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    pub fn network_min(&self) -> Option<Duration> {
        self.network_min
    }
}

/// Serial-number order of `a` after `b`, so `seq` may wrap.
fn seq_after(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < u32::MAX / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn header_round_trips_and_rejects_bad_input() {
        let message = encode_message(Kind::Still, true, 3, 9, b"jpeg");
        let (header, body) = Header::decode(&message).unwrap();
        assert_eq!(
            header,
            Header {
                kind: Kind::Still,
                keyframe: true,
                generation: 3,
                seq: 9,
                len: 4
            }
        );
        assert_eq!(body, b"jpeg");
        assert_eq!(Header::decode(&message[..10]), Err(FrameError::Short));
        assert_eq!(Header::decode(&message[..23]), Err(FrameError::Short));
        let mut bad = message.clone();
        bad[0] = b'X';
        assert_eq!(Header::decode(&bad), Err(FrameError::BadMagic));
        let mut newer = message.clone();
        newer[3] = 2;
        assert_eq!(Header::decode(&newer), Err(FrameError::Version(2)));
        let mut huge = message;
        huge[16..20].copy_from_slice(&(MAX_FRAME_BYTES + 1).to_be_bytes());
        assert_eq!(Header::decode(&huge), Err(FrameError::TooLarge));
        let unknown = encode_message(Kind::Unknown(77), false, 0, 1, b"x");
        assert_eq!(Header::decode(&unknown).unwrap().0.kind, Kind::Unknown(77));
    }

    #[test]
    fn a_full_window_drops_deltas_until_a_keyframe() {
        let t0 = Instant::now();
        let mut flow = FlowControl::new(2, 1 << 20);
        assert_eq!(
            flow.admit(t0, 100, false),
            Admit::Drop {
                keyframe_next: true
            }
        );
        let Admit::Send(first) = flow.admit(t0, 100, true) else {
            panic!("keyframe refused")
        };
        assert!(matches!(flow.admit(t0, 100, false), Admit::Send(_)));
        assert_eq!(
            flow.admit(t0, 100, false),
            Admit::Drop {
                keyframe_next: true
            }
        );
        // The viewer catches up; deltas stay refused until a keyframe restarts the chain.
        let later = t0 + Duration::from_millis(40);
        let delay = flow.on_ack(
            later,
            Ack {
                generation: 0,
                seq: first.seq + 1,
                waited_ms: 15,
            },
        );
        assert_eq!(delay, Some(Duration::from_millis(25)));
        assert_eq!(flow.in_flight(), 0);
        assert_eq!(
            flow.admit(later, 100, false),
            Admit::Drop {
                keyframe_next: true
            }
        );
        assert!(matches!(flow.admit(later, 100, true), Admit::Send(_)));
        assert!(matches!(flow.admit(later, 100, false), Admit::Send(_)));
        assert_eq!(flow.network_min(), Some(Duration::from_millis(25)));
    }

    #[test]
    fn acks_of_an_older_generation_are_ignored() {
        let t0 = Instant::now();
        let mut flow = FlowControl::new(4, 1 << 20);
        flow.admit(t0, 10, true);
        flow.reset();
        assert_eq!(
            flow.on_ack(
                t0,
                Ack {
                    generation: 0,
                    seq: 1,
                    waited_ms: 0
                }
            ),
            None
        );
        let Admit::Send(header) = flow.admit(t0, 10, true) else {
            panic!()
        };
        assert_eq!(header.generation, 1);
    }

    #[test]
    fn losing_every_frame_in_flight_recovers_with_a_keyframe() {
        let t0 = Instant::now();
        let mut flow = FlowControl::new(3, 1 << 20);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(matches!(flow.admit(at(0), 100, true), Admit::Send(_)));
        let Admit::Send(first) = flow.admit(at(33), 100, false) else {
            panic!("delta refused")
        };
        // One acknowledgement measures the network at 40 ms: expiry is 500 ms (floor).
        flow.on_ack(
            at(73),
            Ack {
                generation: 0,
                seq: first.seq,
                waited_ms: 0,
            },
        );
        assert_eq!(flow.expiry(), MIN_EXPIRY);
        for i in 0..3 {
            assert!(matches!(
                flow.admit(at(100 + i * 33), 100, i == 0),
                Admit::Send(_)
            ));
        }
        // Every one of them is lost: the window is full.
        assert_eq!(
            flow.admit(at(200), 100, true),
            Admit::Drop {
                keyframe_next: true
            }
        );
        assert_eq!(flow.poll_timeout(), Some(at(600)));
        assert_eq!(flow.handle_timeout(at(599)), 0);
        assert_eq!(flow.handle_timeout(at(666)), 3);
        assert_eq!(flow.in_flight(), 0);
        // A delta would decode against lost frames; a keyframe restarts the view.
        assert_eq!(
            flow.admit(at(667), 100, false),
            Admit::Drop {
                keyframe_next: true
            }
        );
        assert!(matches!(flow.admit(at(700), 100, true), Admit::Send(_)));
    }

    #[test]
    fn acks_ahead_of_the_sender_or_longer_than_the_trip_change_nothing() {
        let t0 = Instant::now();
        let mut flow = FlowControl::new(4, 1 << 20);
        let Admit::Send(first) = flow.admit(t0, 10, true) else {
            panic!()
        };
        let ahead = Ack {
            generation: 0,
            seq: first.seq + 5,
            waited_ms: 0,
        };
        assert_eq!(flow.on_ack(t0 + Duration::from_millis(30), ahead), None);
        assert_eq!(
            flow.in_flight(),
            1,
            "an ack ahead of anything sent emptied the window"
        );
        let inflated = Ack {
            generation: 0,
            seq: first.seq,
            waited_ms: 5_000,
        };
        assert_eq!(flow.on_ack(t0 + Duration::from_millis(30), inflated), None);
        assert_eq!(
            flow.network_min(),
            None,
            "a wait past the round trip set the network delay"
        );
        assert_eq!(
            flow.in_flight(),
            0,
            "the acknowledgement did not take the frame out of the window"
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 128,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x5eed_0003),
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn decoder_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let _ = Header::decode(&bytes);
            let _ = Ack::decode(&bytes);
        }

        #[test]
        fn header_round_trips(kind in 0u8..6, keyframe in any::<bool>(), generation in any::<u32>(), seq in any::<u32>(), body in proptest::collection::vec(any::<u8>(), 0..40)) {
            let message = encode_message(Kind::from_byte(kind), keyframe, generation, seq, &body);
            let (header, read) = Header::decode(&message).unwrap();
            prop_assert_eq!(header.kind.to_byte(), kind);
            prop_assert_eq!((header.keyframe, header.generation, header.seq), (keyframe, generation, seq));
            prop_assert_eq!(read, body.as_slice());
        }

        #[test]
        fn window_never_exceeds_its_frame_limit(ops in proptest::collection::vec((any::<bool>(), 1u32..5000, any::<bool>()), 0..80)) {
            let t0 = Instant::now();
            let mut flow = FlowControl::new(3, 8000);
            let mut sent: Vec<u32> = Vec::new();
            for (ack, bytes, keyframe) in ops {
                if ack {
                    if let Some(seq) = sent.first().copied() {
                        flow.on_ack(t0, Ack { generation: 0, seq, waited_ms: 0 });
                        sent.remove(0);
                    }
                } else if let Admit::Send(h) = flow.admit(t0, bytes, keyframe) {
                    sent.push(h.seq);
                }
                prop_assert!(flow.in_flight() <= 3);
                prop_assert_eq!(flow.in_flight(), sent.len());
            }
        }
    }
}
