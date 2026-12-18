// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Two direct peers in memory. Keep offer, answer and connection distinct so
//! the watch fixture can verify both signatures before accepting the answer.

use crate::pair::{HOST_SOCKET, VIEWER_SOCKET, crypto};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use vapor_view::peer::{Peer, PeerError, PeerEvent, PeerOutput, PictureId, Role};
use vapor_view::wire::Sdp;

pub const HOST: usize = 0;
pub const VIEWER: usize = 1;

pub struct Link {
    pub peers: [Peer; 2],
    pub now: Instant,
    wire: Vec<(SocketAddr, SocketAddr, Vec<u8>)>,
    pub frames: Vec<(PictureId, Vec<u8>)>,
    pub message: Option<Vec<u8>>,
    channels: [bool; 2],
}

impl Link {
    pub fn new(start: Instant, now: Instant) -> Result<Self, PeerError> {
        let mut link = Self {
            peers: [
                Peer::new(Role::Host, start, crypto()),
                Peer::new(Role::Viewer, start, crypto()),
            ],
            now,
            wire: vec![],
            frames: vec![],
            message: None,
            channels: [false; 2],
        };
        for (i, socket) in [HOST_SOCKET, VIEWER_SOCKET].into_iter().enumerate() {
            link.peers[i].timeout(now)?;
            link.drain(i)?;
            link.peers[i].add_host_candidate(socket)?;
            link.drain(i)?;
        }
        Ok(link)
    }

    pub fn offer(&mut self) -> Result<Sdp, PeerError> {
        let offer = self.peers[VIEWER].offer()?;
        self.drain(VIEWER)?;
        Ok(offer)
    }

    pub fn answer(&mut self, offer: &Sdp) -> Result<Sdp, PeerError> {
        let answer = self.peers[HOST].accept_offer(offer)?;
        self.drain(HOST)?;
        Ok(answer)
    }

    pub fn connect(&mut self, answer: &Sdp) -> Result<(), PeerError> {
        self.peers[VIEWER].accept_answer(answer)?;
        self.drain(VIEWER)?;
        self.advance(100)?;
        if self.channels == [true; 2] && self.peers.iter().all(Peer::is_connected) {
            Ok(())
        } else {
            Err(PeerError::State)
        }
    }

    pub fn drain(&mut self, i: usize) -> Result<(), PeerError> {
        for _ in 0..256 {
            let (output, id) = self.peers[i].poll_with_picture_id()?;
            match output {
                PeerOutput::Event(PeerEvent::Frame {
                    bytes,
                    network_time,
                }) if i == VIEWER && network_time <= self.now => {
                    self.frames.push((id.ok_or(PeerError::State)?, bytes));
                }
                _ if id.is_some() => return Err(PeerError::State),
                PeerOutput::Transmit { from, to, bytes } => self.wire.push((from, to, bytes)),
                PeerOutput::Timeout(_) => return Ok(()),
                PeerOutput::Event(PeerEvent::ChannelOpen) => self.channels[i] = true,
                PeerOutput::Event(PeerEvent::Data(bytes))
                    if i == VIEWER && self.message.is_none() =>
                {
                    self.message = Some(bytes);
                }
                PeerOutput::Event(PeerEvent::Stats { .. } | PeerEvent::Connected) => {}
                PeerOutput::Event(_) => return Err(PeerError::State),
            }
        }
        Err(PeerError::State)
    }

    pub fn advance(&mut self, steps: usize) -> Result<(), PeerError> {
        // Five milliseconds of virtual time in each direction.
        for _ in 0..steps {
            self.now += Duration::from_millis(5);
            for (from, to, bytes) in std::mem::take(&mut self.wire) {
                let i = match to {
                    HOST_SOCKET => HOST,
                    VIEWER_SOCKET => VIEWER,
                    _ => return Err(PeerError::State),
                };
                self.peers[i].receive(self.now, from, to, &bytes)?;
                self.drain(i)?;
            }
            for i in [HOST, VIEWER] {
                self.peers[i].timeout(self.now)?;
                self.drain(i)?;
            }
        }
        Ok(())
    }
}
