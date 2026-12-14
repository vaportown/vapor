// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The viewer keeps bounded encrypted ranges. Every cache hit requires a fresh
//! check of host-side session permission, pairing, expiry, and file revision.

use super::{Error, Result};
use std::collections::VecDeque;
use vapor_files::sealed::{PREVIEW_BLOCK, PairAuthority, Pairing, PreviewBlock, PreviewTicket};
use zeroize::Zeroizing;

const MEMORY: usize = 4 << 20;

pub trait PreviewTransport {
    /// Seconds on the authenticated session time base.
    fn now(&self) -> u64;
    /// Ask the host to run Previews::validate. Refuse cached ranges offline.
    fn validate(&mut self, ticket: &PreviewTicket) -> Result<()>;
    fn range(&mut self, ticket: &PreviewTicket, index: usize) -> Result<PreviewBlock>;
}

pub struct PreviewReader {
    ticket: PreviewTicket,
    ranges: VecDeque<(usize, PreviewBlock)>,
    bytes: usize,
    last: u64,
}

/// Volatile authenticated bytes. No serializer or printer.
pub struct PreviewRange(Zeroizing<Vec<u8>>);
impl std::ops::Deref for PreviewRange {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl PreviewReader {
    pub fn new(pair: &Pairing, ticket: PreviewTicket) -> Result<Self> {
        if ticket.pairing() != pair || ticket.bytes() > MEMORY as u64 {
            return Err(Error::Denied);
        }
        Ok(Self {
            ticket,
            ranges: VecDeque::new(),
            bytes: 0,
            last: 0,
        })
    }

    fn check(&mut self, auth: &impl PairAuthority, remote: &impl PreviewTransport) -> Result<u64> {
        let now = remote.now();
        if now < self.last || auth.paired_key(self.ticket.pairing()).is_none() {
            self.clear();
            return Err(Error::Denied);
        }
        self.last = now;
        Ok(now)
    }

    pub fn clear(&mut self) {
        self.ranges.clear();
        self.bytes = 0;
    }

    fn block(
        &mut self,
        auth: &impl PairAuthority,
        remote: &mut impl PreviewTransport,
        i: usize,
    ) -> Result<vapor_files::sealed::PreviewBytes> {
        let now = self.check(auth, remote)?;
        if let Some((_, block)) = self
            .ranges
            .iter()
            .find(|(index, b)| *index == i && b.expires > now)
        {
            return self.ticket.open(auth, i, now, block);
        }
        let block = remote.range(&self.ticket, i)?;
        let now = self.check(auth, remote)?;
        let clear = self.ticket.open(auth, i, now, &block)?;
        let size = block.object.bytes.len();
        while self.bytes + size > MEMORY {
            let (_, removed) = self.ranges.pop_front().ok_or(Error::Limit)?;
            self.bytes -= removed.object.bytes.len();
        }
        self.bytes += size;
        self.ranges.push_back((i, block));
        Ok(clear)
    }

    pub fn prefetch(
        &mut self,
        auth: &impl PairAuthority,
        remote: &mut impl PreviewTransport,
    ) -> Result<()> {
        self.check(auth, remote)?;
        remote.validate(&self.ticket)?;
        let last = (self.ticket.bytes() as usize).saturating_sub(1) / PREVIEW_BLOCK;
        self.block(auth, remote, 0)?;
        if last != 0 {
            self.block(auth, remote, last)?;
        }
        Ok(())
    }

    // spec[impl files.preview.range-encrypted]
    // spec[impl files.preview.no-library-copy]
    pub fn read_preview_range(
        &mut self,
        auth: &impl PairAuthority,
        remote: &mut impl PreviewTransport,
        offset: u64,
        length: usize,
    ) -> Result<PreviewRange> {
        let start = usize::try_from(offset).map_err(|_| Error::Invalid)?;
        let end = start.checked_add(length).ok_or(Error::Invalid)?;
        if end > self.ticket.bytes() as usize || length == 0 {
            return Err(Error::Invalid);
        }
        self.check(auth, remote)?;
        if let Err(error) = remote.validate(&self.ticket) {
            self.clear();
            return Err(error);
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(length));
        for i in start / PREVIEW_BLOCK..=(end - 1) / PREVIEW_BLOCK {
            let clear = self.block(auth, remote, i)?;
            let base = i * PREVIEW_BLOCK;
            let range = start.saturating_sub(base)..(end - base).min(clear.len());
            bytes.extend_from_slice(clear.get(range).ok_or(Error::Invalid)?);
        }
        self.check(auth, remote)?;
        if bytes.len() != length {
            return Err(Error::Invalid);
        }
        Ok(PreviewRange(bytes))
    }
}
