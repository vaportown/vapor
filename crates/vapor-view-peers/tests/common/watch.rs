// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A single synthetic visit. Each request and reply is an ASCII tag, a u32
//! big-endian size and exactly that many bytes. The Swift fixture verifies
//! presence before A, the signed answer before V, and the signed heartbeat
//! and picture metadata after transport. No input, socket, or relay.
//!
//! R announces VWW1. O returns the offer digest and SDP. A accepts the digest,
//! a 65-byte public key and view ID. It returns the answer and payload digests,
//! u32 SDP length, the SDP and the exact Answer JSON. V confirms all three
//! digests in order. H sends an opaque pulse. F sends Annex B and returns its
//! u32 RTP timestamp. M accepts that timestamp followed by metadata, returning
//! the received timestamp, u32 metadata length, metadata and picture. D drops
//! the connection. E exits. An invalid request ends the visit with X.
// spec[ref view.browser.embedded]

use crate::picture_link::{HOST, Link, VIEWER};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use vapor_view::peer::PictureId;
use vapor_view::wire::{
    Answer, AnswerBody, B64, CHALLENGE_TTL_MS, Id, Limits, MAX_PAYLOAD_BYTES, MAX_SDP_BYTES, Sdp,
    fingerprint_digest,
};

const CHALLENGE: Duration = Duration::from_millis(CHALLENGE_TTL_MS);
const WATCH: Duration = Duration::from_secs(120);
const HEARTBEAT: Duration = Duration::from_secs(8);
const MATCH: Duration = Duration::from_secs(3);
const ACCESS_UNIT: usize = 2 * 1024 * 1024;
const METADATA: usize = 8 * 1024;
const STAMPED: usize = 4 + METADATA;

pub type Record = (u8, Vec<u8>);

pub fn read(input: &mut impl Read) -> Option<Record> {
    let mut header = [0; 5];
    input.read_exact(&mut header).ok()?;
    let tag = header[0];
    let n = u32::from_be_bytes(header[1..].try_into().ok()?) as usize;
    match (tag, n) {
        (b'O' | b'D' | b'E', 0)
        | (b'A', 98..=161)
        | (b'V', 96)
        | (b'H', 1..=METADATA)
        | (b'F', 5..=ACCESS_UNIT)
        | (b'M', 5..=STAMPED) => {}
        _ => return None,
    }
    let mut body = vec![0; n];
    input.read_exact(&mut body).ok()?;
    Some((tag, body))
}

fn reply(out: &mut impl Write, tag: u8, bytes: &[u8]) -> io::Result<()> {
    out.write_all(&[tag])?;
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(bytes)?;
    out.flush()
}

#[derive(Clone, Copy)]
struct Binding {
    offer: [u8; 32],
    answer: [u8; 32],
    payload: [u8; 32],
}

impl Binding {
    fn matches(&self, link: &Link) -> bool {
        link.peers[VIEWER].fingerprint_digest() == Some(self.offer)
            && link.peers[HOST].fingerprint_digest() == Some(self.answer)
            && link.peers.iter().all(|p| p.is_connected())
    }
}

enum Stage {
    New,
    Offered(Sdp),
    Answered(Sdp, Binding),
    AwaitingPulse(Binding),
    Watching(Binding),
    Closed,
}

struct Visit {
    stage: Stage,
    link: Option<Box<Link>>,
    until: Instant,
    pulse_due: Option<Instant>,
    pending: Option<(Instant, PictureId)>,
}

impl Visit {
    fn new(now: Instant) -> Self {
        Self {
            stage: Stage::New,
            link: None,
            until: now + CHALLENGE,
            pulse_due: None,
            pending: None,
        }
    }

    fn deadline(&self) -> Instant {
        let live = self.pulse_due.unwrap_or(self.until).min(self.until);
        self.pending.map_or(live, |(due, _)| due.min(live))
    }

    fn close(&mut self) {
        self.stage = Stage::Closed;
        self.pending = None;
        self.link = None;
    }

    /// Check both sides of a potentially slow exchange. A late pulse cannot
    /// revive a connection or extend the deadline for a pending picture.
    fn exchange(&mut self, input: Record, now: impl Fn() -> Instant) -> Option<Vec<u8>> {
        let deadline = self.deadline();
        let start = now();
        let result = (start < deadline)
            .then(|| self.step(input, start))
            .flatten()
            .filter(|_| now() < deadline.min(self.deadline()));
        if result.is_none() {
            self.close();
        }
        result
    }

    fn step(&mut self, (tag, bytes): Record, now: Instant) -> Option<Vec<u8>> {
        if tag == b'D' && !matches!(self.stage, Stage::Closed) {
            self.close();
            return Some(Vec::new());
        }
        match (&self.stage, tag) {
            (Stage::New, b'O') => {
                let mut link = Box::new(Link::new(now, now).ok()?);
                let offer = link.offer().ok()?;
                let mut out = digest(&offer)?.to_vec();
                out.extend_from_slice(offer.0.as_bytes());
                self.link = Some(link);
                self.stage = Stage::Offered(offer);
                self.until = now + CHALLENGE;
                Some(out)
            }
            (Stage::Offered(offer), b'A') => {
                let (digest_bytes, rest) = bytes.split_at_checked(32)?;
                let (key, view) = rest.split_at_checked(65)?;
                let offer_digest = digest(offer)?;
                if digest_bytes != offer_digest || key[0] != 4 || view.is_empty() {
                    return None;
                }
                let view = Id::new(std::str::from_utf8(view).ok()?)?;
                let answer = self.link.as_mut()?.answer(offer).ok()?;
                let payload = serde_json::to_vec(&Answer {
                    view,
                    seq: 1,
                    body: AnswerBody::Open {
                        answer: answer.clone(),
                        host_view_key: B64(key.to_vec()),
                        turn: None,
                        limits: Limits {
                            idle_ms: WATCH.as_millis() as u64,
                            absolute_ms: 600_000,
                        },
                    },
                })
                .ok()?;
                let binding = Binding {
                    offer: offer_digest,
                    answer: digest(&answer)?,
                    payload: Sha256::digest(&payload).into(),
                };
                if binding.offer == binding.answer || payload.len() > MAX_PAYLOAD_BYTES {
                    return None;
                }
                let mut out = [binding.answer, binding.payload].concat();
                out.extend_from_slice(&(answer.0.len() as u32).to_be_bytes());
                out.extend_from_slice(answer.0.as_bytes());
                out.extend_from_slice(&payload);
                self.stage = Stage::Answered(answer, binding);
                Some(out)
            }
            (Stage::Answered(answer, binding), b'V') => {
                if bytes != [binding.offer, binding.answer, binding.payload].concat() {
                    return None;
                }
                let link = self.link.as_mut()?;
                link.connect(answer).ok()?;
                if !binding.matches(link) {
                    return None;
                }
                self.stage = Stage::AwaitingPulse(*binding);
                // Count the watch from O. No pictures until the first pulse.
                self.until = self.until - CHALLENGE + WATCH;
                self.pulse_due = Some(now + HEARTBEAT);
                Some(bytes)
            }
            (Stage::AwaitingPulse(binding) | Stage::Watching(binding), b'H')
                if self.pending.is_none() =>
            {
                let link = self.link.as_mut()?;
                if !binding.matches(link) {
                    return None;
                }
                let pulse = deliver(link, &bytes)?;
                if !binding.matches(link) {
                    return None;
                }
                self.stage = Stage::Watching(*binding);
                self.pulse_due = Some(now + HEARTBEAT);
                Some(pulse)
            }
            (Stage::Watching(binding), _) => {
                let link = self.link.as_mut()?;
                if !binding.matches(link) {
                    return None;
                }
                let result = match tag {
                    b'F' if self.pending.is_none() && link.message.is_none() => {
                        if !bytes.starts_with(&[0, 0, 0, 1]) {
                            return None;
                        }
                        let sent = link.peers[HOST].send_frame_with_id(link.now, &bytes).ok()?;
                        link.drain(HOST).ok()?;
                        for _ in 0..600 {
                            link.advance(1).ok()?;
                            if !link.frames.is_empty() {
                                break;
                            }
                        }
                        let [(received, frame)] = link.frames.as_slice() else {
                            return None;
                        };
                        if *received != sent || *frame != bytes {
                            return None;
                        }
                        self.pending = Some((now + MATCH, sent));
                        sent.rtp_timestamp().to_be_bytes().to_vec()
                    }
                    b'M' => {
                        let (_, sent) = self.pending.take()?;
                        if bytes.get(..4)? != sent.rtp_timestamp().to_be_bytes() {
                            return None;
                        }
                        let stamped = deliver(link, &bytes)?;
                        let [(received, frame)] = link.frames.as_slice() else {
                            return None;
                        };
                        if *received != sent {
                            return None;
                        }
                        let mut out = received.rtp_timestamp().to_be_bytes().to_vec();
                        out.extend_from_slice(&((stamped.len() - 4) as u32).to_be_bytes());
                        out.extend_from_slice(&stamped[4..]);
                        out.extend_from_slice(frame);
                        link.frames.clear();
                        out
                    }
                    _ => return None,
                };
                binding.matches(link).then_some(result)
            }
            _ => None,
        }
    }
}

fn digest(sdp: &Sdp) -> Option<[u8; 32]> {
    if sdp.0.len() > MAX_SDP_BYTES {
        return None;
    }
    fingerprint_digest(&sdp.0).ok()
}

/// Only bytes received through the ordered host-to-viewer data channel leave
/// this function. Bound the simulated network to three seconds per record.
fn deliver(link: &mut Link, bytes: &[u8]) -> Option<Vec<u8>> {
    if link.message.is_some() || !link.peers[HOST].send_data(bytes).ok()? {
        return None;
    }
    link.drain(HOST).ok()?;
    for _ in 0..600 {
        link.advance(1).ok()?;
        if let Some(message) = link.message.take() {
            return (message == bytes).then_some(message);
        }
    }
    None
}

pub fn serve(rx: mpsc::Receiver<Record>, mut out: impl Write) -> io::Result<()> {
    let mut visit = Visit::new(Instant::now());
    reply(&mut out, b'R', b"VWW1")?;
    loop {
        let left = visit.deadline().saturating_duration_since(Instant::now());
        let Ok(record) = rx.recv_timeout(left) else {
            break;
        };
        let tag = record.0;
        if tag == b'E' {
            return reply(&mut out, tag, &[]);
        }
        let Some(bytes) = visit.exchange(record, Instant::now) else {
            break;
        };
        reply(&mut out, tag, &bytes)?;
    }
    reply(&mut out, b'X', &[])
}

#[cfg(test)]
#[path = "watch_cases.rs"]
mod tests;
