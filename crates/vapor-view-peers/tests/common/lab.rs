// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The offscreen Browser test supplies one Annex B access unit (F) or one input
//! message (I) at a time. Each record starts with its ASCII tag and a big-endian
//! u32 byte count. Wait for R before sending. Each reply carries the receiving
//! peer's bytes. Empty B returns the viewer offer and host answer fingerprint
//! digests in that order (32 bytes each). D cuts the simulated link. Subsequent
//! requests, including B, return X.
//!
//! Like the peer simulations, this exercises transport only. Offer and answer
//! stay inside Pair. The pipes expose no signalling, sockets, or Browser actions.

use crate::pair::Pair;
use crate::sim::{Firewall, Link};
use std::io::{self, Error, ErrorKind, Read, Write};
use std::time::Duration;
use vapor_view::ladder::{Policy, Rung};
use vapor_view::wire::MAX_PAYLOAD_BYTES;

const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const DELIVERY: Duration = Duration::from_secs(15);

fn reply(out: &mut impl Write, tag: u8, bytes: &[u8]) -> io::Result<()> {
    out.write_all(&[tag])?;
    out.write_all(&(bytes.len() as u32).to_be_bytes())?;
    out.write_all(bytes)?;
    out.flush()
}

fn request(input: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut tag = [0];
    if input.read(&mut tag)? == 0 {
        return Ok(None);
    }
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    match (tag[0], size) {
        (b'F', 5..=FRAME_LIMIT) | (b'I', 1..=MAX_PAYLOAD_BYTES) | (b'B' | b'D', 0) => {}
        _ => return Err(Error::new(ErrorKind::InvalidData, "Invalid lab record")),
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    if tag[0] == b'F' && !bytes.starts_with(&[0, 0, 0, 1]) {
        return Err(Error::new(ErrorKind::InvalidData, "Expected Annex B"));
    }
    Ok(Some((tag[0], bytes)))
}

pub fn serve(input: impl Read, out: impl Write) -> io::Result<()> {
    let mut pair = Pair::new(47, Link::clean(5), Firewall::default(), Policy::Any);
    if !pair.connect() || pair.viewer.rung() != Some(Rung::Direct) {
        return Err(Error::other("WebRTC peers did not connect"));
    }
    serve_connected(pair, input, out)
}

fn serve_connected(pair: Pair, mut input: impl Read, mut out: impl Write) -> io::Result<()> {
    reply(&mut out, b'R', &[])?;
    let mut live = Some(pair);
    while let Some((tag, bytes)) = request(&mut input)? {
        let Some(pair) = live.as_mut() else {
            reply(&mut out, b'X', &[])?;
            continue;
        };
        let received = match tag {
            b'B' => {
                let offer = pair.viewer.fingerprint_digest();
                let answer = pair.host.fingerprint_digest();
                let Some((offer, answer)) = offer.zip(answer) else {
                    return Err(Error::other("Missing WebRTC peer fingerprint"));
                };
                reply(&mut out, tag, &[offer, answer].concat())?;
                continue;
            }
            b'F' => {
                pair.host
                    .send_frame(pair.net.now, &bytes)
                    .map_err(Error::other)?;
                if !pair.run_until(DELIVERY, |p| !p.frames.is_empty()) {
                    return Err(Error::other("Viewer received no frame"));
                }
                pair.frames.pop().unwrap().1
            }
            b'I' => {
                if !pair
                    .viewer
                    .send_data(pair.net.now, &bytes)
                    .map_err(Error::other)?
                    || !pair.run_until(DELIVERY, |p| !p.to_host.is_empty())
                {
                    return Err(Error::other("Host received no input"));
                }
                std::mem::take(&mut pair.to_host)
            }
            b'D' => {
                pair.net.firewall.block_udp = true;
                pair.net.firewall.tcp_ports = Some(vec![]);
                if !pair.run_until(DELIVERY, |p| p.viewer.rung() == Some(Rung::Stills)) {
                    return Err(Error::other("Viewer did not detect the outage"));
                }
                live = None;
                Vec::new()
            }
            _ => unreachable!(),
        };
        if received != bytes {
            return Err(Error::other("Peer bytes changed in transit"));
        }
        reply(&mut out, tag, &received)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_follows_the_connected_peers_and_expires_with_the_link() {
        let mut pair = Pair::new(47, Link::clean(5), Firewall::default(), Policy::Any);
        assert!(pair.connect());
        let offer = pair.viewer.fingerprint_digest().unwrap();
        let answer = pair.host.fingerprint_digest().unwrap();
        assert_ne!(offer, answer);
        let mut expected = b"R\0\0\0\0".to_vec();
        let binding = [offer, answer].concat();
        reply(&mut expected, b'B', &binding).unwrap();
        reply(&mut expected, b'I', b"move").unwrap();
        reply(&mut expected, b'B', &binding).unwrap();
        reply(&mut expected, b'D', &[]).unwrap();
        reply(&mut expected, b'X', &[]).unwrap();
        let commands = b"B\0\0\0\0I\0\0\0\x04moveB\0\0\0\0D\0\0\0\0B\0\0\0\0";
        let mut received = Vec::new();
        serve_connected(pair, &commands[..], &mut received).unwrap();
        assert_eq!(received, expected);

        let mut next = Vec::new();
        serve(&b"B\0\0\0\0"[..], &mut next).unwrap();
        assert_eq!(next.len(), 74);
        assert_eq!(&next[..10], b"R\0\0\0\0B\0\0\0\x40");
        assert_ne!(&next[10..42], &offer);
        assert_ne!(&next[42..], &answer);
    }

    #[test]
    fn browser_frames_and_input_cross_one_connection_until_the_path_drops() {
        let mut frame = vec![0, 0, 0, 1, 0x67, 0x64, 0, 31, 0, 0, 0, 1, 0x68, 0x80];
        frame.extend([0, 0, 0, 1, 0x65]);
        frame.extend([0x42; 8192]); // Force fragmentation across RTP packets.
        let mut commands = Vec::new();
        reply(&mut commands, b'F', &frame).unwrap();
        reply(&mut commands, b'I', b"down").unwrap();
        reply(&mut commands, b'I', b"up").unwrap();
        reply(&mut commands, b'F', &[0, 0, 0, 1, 0x41, 0x80]).unwrap();
        reply(&mut commands, b'D', &[]).unwrap();
        let mut expected = b"R\0\0\0\0".to_vec();
        expected.extend(&commands);
        reply(&mut commands, b'I', b"late").unwrap();
        reply(&mut commands, b'F', &frame).unwrap();
        expected.extend(b"X\0\0\0\0X\0\0\0\0");
        let mut received = Vec::new();
        serve(&commands[..], &mut received).unwrap();
        assert_eq!(received, expected);
    }

    #[test]
    fn incomplete_unknown_and_oversized_lab_records_fail_closed() {
        for mut record in [&b"I\0\0"[..], b"F\0\0\0\x05\0\0\0\x01"] {
            assert_eq!(
                request(&mut record).unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        }
        for mut record in [
            &b"F\0\0\0\x05avcc!"[..],
            b"B\0\0\0\x01",
            b"D\0\0\0\x01",
            b"F\0\x20\0\x01",
            b"I\0\0\x30\x01",
            b"P\0\0\0\0",
        ] {
            assert_eq!(
                request(&mut record).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
    }
}
