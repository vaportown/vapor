// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Drive the actual H.264 packetizer, DTLS and SRTP in memory. The existing
//! transport tests and Browser lab keep using the original frame API.

use crate::picture_link::{HOST, Link, VIEWER};
use std::time::{Duration, Instant};
use vapor_view::peer::{PeerError, PictureId};

impl Link {
    fn connected_at(tick: u32) -> Self {
        let start = Instant::now();
        let elapsed = Duration::from_nanos((u64::from(tick) * 1_000_000_000).div_ceil(90_000));
        // Advance the virtual clock before negotiation for the wrap test.
        let mut link = Self::new(start, start + elapsed - Duration::from_millis(500)).unwrap();
        assert_eq!(
            link.peers[HOST].send_frame_with_id(link.now, &[0, 0, 0, 1, 0x65]),
            Err(PeerError::State)
        );
        link.negotiate();
        assert_eq!(link.now, start + elapsed);
        assert_eq!(
            link.peers[VIEWER].send_frame_with_id(link.now, &[0, 0, 0, 1, 0x65]),
            Err(PeerError::State)
        );
        link
    }

    fn negotiate(&mut self) {
        let offer = self.offer().unwrap();
        let answer = self.answer(&offer).unwrap();
        self.connect(&answer).unwrap();
    }

    fn send(&mut self, capture: Instant, unit: &[u8]) -> PictureId {
        let id = self.peers[HOST].send_frame_with_id(capture, unit).unwrap();
        self.drain(HOST).unwrap();
        id
    }
}

fn picture() -> Vec<u8> {
    // One IDR NAL large enough to cross multiple RTP packets.
    let mut unit = vec![0, 0, 0, 1, 0x65];
    unit.resize(3100, 0x57);
    unit
}

#[test]
fn identical_pictures_in_one_tick_keep_their_ids_through_wrap() {
    let mut link = Link::connected_at(u32::MAX);
    let bytes = picture();
    let capture = link.now;
    let first = link.send(capture, &bytes);
    let second = link.send(capture, &bytes);
    let third = link.send(capture + Duration::from_nanos(1), &bytes);
    assert_eq!(first.rtp_timestamp(), u32::MAX);
    assert_eq!(second.rtp_timestamp(), 0);
    assert_eq!(third.rtp_timestamp(), 1);
    link.advance(100).unwrap();
    let later = link.send(link.now, &bytes);
    link.advance(100).unwrap();
    // A half-second gap uses the media clock again, not a frame ordinal.
    assert_eq!(later.rtp_timestamp(), 44_999);
    let ids: Vec<_> = link.frames.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [first, second, third, later]);
    assert!(link.frames.iter().all(|(_, unit)| *unit == bytes));
}

#[test]
fn a_restarted_path_keeps_the_clock_but_a_replacement_connection_has_new_ids() {
    let bytes = picture();
    let mut link = Link::connected_at(90_000);
    let capture = link.now;
    let first = link.send(capture, &bytes);
    link.advance(100).unwrap();
    assert_eq!(link.frames, [(first, bytes.clone())]);
    link.negotiate();
    // A delayed capture still consumes a new tick, including a write made
    // through the original API between two correlated writes.
    link.peers[HOST].send_frame(capture, &bytes).unwrap();
    link.drain(HOST).unwrap();
    let after = link.send(capture, &bytes);
    link.advance(100).unwrap();
    assert_eq!(link.frames.len(), 3);
    assert_eq!(link.frames[1].0.rtp_timestamp(), 90_001);
    assert_eq!(after.rtp_timestamp(), 90_002);
    assert_eq!(link.frames[2].0, after);

    let mut replacement = Link::connected_at(90_000);
    let next = replacement.send(replacement.now, &bytes);
    replacement.advance(100).unwrap();
    assert_eq!(replacement.frames, [(next, bytes)]);
    assert_eq!(first.rtp_timestamp(), next.rtp_timestamp());
    assert_ne!(first, next);
}
