// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use std::cell::Cell;

fn send(visit: &mut Visit, now: Instant, tag: u8, bytes: &[u8]) -> Option<Vec<u8>> {
    visit.exchange((tag, bytes.to_vec()), || now)
}

fn offer(visit: &mut Visit, now: Instant) -> Vec<u8> {
    let bytes = send(visit, now, b'O', &[]).unwrap();
    let sdp = std::str::from_utf8(&bytes[32..]).unwrap();
    assert_eq!(fingerprint_digest(sdp).unwrap(), bytes[..32]);
    let mut request = bytes[..32].to_vec();
    request.extend([4; 65]); // Shape only. The caller verifies both keys.
    request.extend(b"sample-visit");
    request
}

fn answer(visit: &mut Visit, now: Instant) -> Vec<u8> {
    let request = offer(visit, now);
    let bytes = send(visit, now, b'A', &request).unwrap();
    let len = u32::from_be_bytes(bytes[64..68].try_into().unwrap()) as usize;
    let (sdp, payload) = bytes[68..].split_at(len);
    let sdp = std::str::from_utf8(sdp).unwrap();
    assert_eq!(fingerprint_digest(sdp).unwrap(), bytes[..32]);
    assert_eq!(Sha256::digest(payload)[..], bytes[32..64]);
    assert_ne!(bytes[..32], request[..32]);
    let parsed: Answer = serde_json::from_slice(payload).unwrap();
    assert_eq!(
        parsed,
        Answer {
            view: "sample-visit".into(),
            seq: 1,
            body: AnswerBody::Open {
                answer: Sdp(sdp.to_owned()),
                host_view_key: B64(vec![4; 65]),
                turn: None,
                limits: Limits {
                    idle_ms: 120_000,
                    absolute_ms: 600_000
                },
            }
        }
    );
    [&request[..32], &bytes[..64]].concat()
}

fn open(now: Instant) -> Visit {
    let mut visit = Visit::new(now);
    let transcript = answer(&mut visit, now);
    assert_eq!(
        send(&mut visit, now, b'V', &transcript).unwrap(),
        transcript
    );
    visit
}

fn pulse(visit: &mut Visit, now: Instant) {
    assert_eq!(send(visit, now, b'H', b"pulse").unwrap(), b"pulse");
}

fn frame() -> Vec<u8> {
    let mut frame = vec![0, 0, 0, 1, 0x65];
    frame.resize(16000, 0x4f);
    frame
}

#[test]
fn matches_each_encrypted_picture_to_one_message_even_for_identical_pixels() {
    let now = Instant::now();
    let mut visit = open(now);
    pulse(&mut visit, now);
    let unit = frame();
    let mut last = None;
    for bytes in [vec![3], vec![9; METADATA]] {
        let stamp = send(&mut visit, now, b'F', &unit).unwrap();
        assert_eq!(stamp.len(), 4);
        assert_ne!(last.as_ref(), Some(&stamp));
        let message = [&stamp[..], &bytes].concat();
        let out = send(&mut visit, now, b'M', &message).unwrap();
        assert_eq!(out[..4], stamp);
        assert_eq!(out[4..8], (bytes.len() as u32).to_be_bytes());
        assert_eq!(out[8..8 + bytes.len()], bytes);
        assert_eq!(out[8 + bytes.len()..], unit);
        last = Some(stamp);
    }
    assert!(send(&mut visit, now, b'M', b"again").is_none());
    assert!(visit.link.is_none());
}

#[test]
fn opening_requires_the_original_offer_and_all_three_confirmed_digests() {
    let now = Instant::now();
    for index in [0, 32] {
        let mut visit = Visit::new(now);
        let mut request = offer(&mut visit, now);
        request[index] ^= 1;
        assert!(send(&mut visit, now, b'A', &request).is_none());
        assert!(visit.link.is_none());
    }
    for index in [0, 32, 64] {
        let mut visit = Visit::new(now);
        let mut request = answer(&mut visit, now);
        request[index] ^= 1;
        assert!(send(&mut visit, now, b'V', &request).is_none());
        assert!(send(&mut visit, now, b'O', &[]).is_none());
    }
}

#[test]
fn no_picture_before_first_pulse_or_after_replacement() {
    let now = Instant::now();
    let mut visit = open(now);
    assert!(send(&mut visit, now, b'F', &frame()).is_none());
    let mut visit = open(now);
    pulse(&mut visit, now);
    visit.link = open(now).link;
    assert!(send(&mut visit, now, b'F', &frame()).is_none());
}

#[test]
fn no_second_slot_wrong_stamp_or_late_match_and_disconnect_clears_the_slot() {
    let now = Instant::now();
    for tag in *b"FMDL" {
        let mut visit = open(now);
        pulse(&mut visit, now);
        let mut stamp = send(&mut visit, now, b'F', &frame()).unwrap();
        stamp.push(3);
        match tag {
            b'F' => assert!(send(&mut visit, now, b'F', &frame()).is_none()),
            b'M' => {
                stamp[0] ^= 1;
                assert!(send(&mut visit, now, b'M', &stamp).is_none());
            }
            b'D' => assert_eq!(send(&mut visit, now, b'D', &[]), Some(Vec::new())),
            _ => assert!(send(&mut visit, now + MATCH, b'M', &stamp).is_none()),
        }
        assert!(visit.pending.is_none() && visit.link.is_none());
        assert!(send(&mut visit, now, b'H', b"late").is_none());
    }
}

#[test]
fn strict_deadlines_cover_challenge_pulse_and_picture_without_sleeping() {
    let start = Instant::now();
    let mut visit = Visit::new(start);
    let request = answer(&mut visit, start);
    assert!(send(&mut visit, start + CHALLENGE, b'V', &request).is_none());

    let mut visit = open(start);
    pulse(&mut visit, start);
    let last = start + HEARTBEAT - Duration::from_millis(1);
    let mut stamp = send(&mut visit, last, b'F', &frame()).unwrap();
    stamp.push(1);
    assert!(send(&mut visit, last, b'M', &stamp).is_some());
    let clock = Cell::new(last);
    assert!(
        visit
            .exchange((b'H', vec![1]), || clock.replace(start + HEARTBEAT))
            .is_none()
    );
    assert!(visit.link.is_none());

    let mut visit = open(start);
    for i in 0..=17 {
        pulse(&mut visit, start + Duration::from_secs(i * 7));
    }
    assert!(send(&mut visit, start + WATCH, b'H', &[1]).is_none());
}

#[test]
fn invalid_commands_refuse_once_and_a_normal_exit_acknowledges() {
    for (tag, result) in [(b'E', b'E'), (b'H', b'X')] {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send((tag, vec![])).unwrap();
        let mut out = Vec::new();
        serve(rx, &mut out).unwrap();
        let mut bytes = out.as_slice();
        assert_eq!(bytes[..9], *b"R\0\0\0\x04VWW1");
        bytes = &bytes[9..];
        assert_eq!(bytes, &[result, 0, 0, 0, 0]);
    }
    for (tag, size) in [
        (b'A', 97),
        (b'A', 162),
        (b'H', 0),
        (b'H', METADATA + 1),
        (b'M', 4),
        (b'M', STAMPED + 1),
        (b'F', ACCESS_UNIT + 1),
        (b'V', 95),
        (b'O', 1),
        (b'I', 1),
        (b'E', 1),
    ] {
        let mut packet = vec![tag];
        packet.extend((size as u32).to_be_bytes());
        packet.resize(5 + size, 0);
        assert!(read(&mut packet.as_slice()).is_none());
    }
}

proptest! {
    #[test]
    fn parser_advances_by_exactly_one_bounded_record_or_stops(
        tag in prop_oneof![Just(b'M'), Just(b'H'), Just(b'F'), any::<u8>()],
        body in prop::collection::vec(any::<u8>(), 0..180),
        n in any::<u32>(),
        valid_size in any::<bool>(),
    ) {
        let size = if valid_size { body.len() as u32 } else { n };
        let mut packet = vec![tag];
        packet.extend(size.to_be_bytes());
        packet.extend(&body);
        let mut rest = packet.as_slice();
        if let Some((seen, bytes)) = read(&mut rest) {
            prop_assert_eq!(seen, tag);
            prop_assert_eq!(bytes.len(), size as usize);
            prop_assert!(bytes.len() <= ACCESS_UNIT);
            prop_assert_eq!([bytes.as_slice(), rest].concat(), body);
        }
    }
}
