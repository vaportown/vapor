// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Opt-in, synchronous host adapter for one approved library preview.
//! Run on a blocking worker. A host-owned reference never crosses the link.
//! No route, grant issuer, pairing secret or user consent is installed here.

use super::{
    Caller, DaemonState, FileId, FileKind, Service, has_uncleared_hold, manifest, session_may_see,
};
use std::path::{Path, PathBuf};
use vapor_app_core::sealed_files::PreviewTransport;
use vapor_files::sealed::{
    Digest, Error, PairAuthority, Pairing, PreviewAuthority, PreviewBlock, PreviewKind,
    PreviewTicket, Previews, Result,
};

/// Current host approval for a read-only preview. The granting application
/// must supply this from its own state. Do not accept it from a tab or peer.
#[derive(Clone, Eq, PartialEq)]
pub struct ApprovedRead {
    /// Host-generated identity, unique on each approval, including a regrant.
    /// This keeps an earlier preview revoked even between two reader polls.
    pub grant_id: Digest,
    pub pair: Pairing,
    pub host: String,
    pub record: String,
    pub wrapper: String,
    pub file: FileId,
    pub sha256: Digest,
    pub kind: PreviewKind,
}

/// A current pairing alone does not grant access to any file. Implementors
/// check an explicit read approval for this device and live session. Rotate
/// the pairing session on reconnect and revoke the old link on disconnect.
pub trait ReadAuthority: PairAuthority {
    fn approved_read(&self, pair: &Pairing, file: &FileId) -> Option<ApprovedRead>;
}

/// Retain locally for the duration of the preview. Only the opaque ticket
/// goes to the authenticated viewer.
pub struct Reference {
    ticket: PreviewTicket,
    approval: ApprovedRead,
    path: PathBuf,
}

impl Reference {
    pub fn ticket(&self) -> &PreviewTicket {
        &self.ticket
    }
}

impl ApprovedRead {
    fn current(
        &self,
        state: &DaemonState,
        auth: &impl ReadAuthority,
    ) -> Result<(Service, manifest::FileMeta)> {
        if state.host_id().0 != self.host
            || auth.paired_key(&self.pair).is_none()
            || auth.approved_read(&self.pair, &self.file).as_ref() != Some(self)
            || Caller::live_record(state, &self.wrapper).as_deref() != Some(self.record.as_str())
        {
            return Err(Error::Denied);
        }
        let service = Service::open(state)?;
        let tx = service.db.unchecked_transaction()?;
        Caller::Session {
            record: self.record.clone(),
            wrapper: self.wrapper.clone(),
        }
        .confirm(&tx, &self.host)
        .map_err(|_| Error::Denied)?;
        // Use the local session's visibility rules in addition to the paired
        // read grant. Reject trash, held and origin-only objects.
        let row = service.library.transfer_metadata(&tx, &self.file)?;
        if row.origin != self.host
            || !session_may_see(&tx, &row, &self.record)?
            || has_uncleared_hold(&tx, &self.file)?
        {
            return Err(Error::Denied);
        }
        let permitted = match self.kind {
            PreviewKind::Text => {
                matches!(
                    row.mime.as_str(),
                    "text/plain" | "text/markdown" | "application/json"
                ) && matches!(
                    row.kind,
                    FileKind::Markdown
                        | FileKind::Transcript
                        | FileKind::Page
                        | FileKind::Value
                        | FileKind::Other
                )
            }
            PreviewKind::Png => row.kind == FileKind::Image && row.mime == "image/png",
        };
        if !permitted {
            return Err(Error::Denied);
        }
        if row.bytes == 0 || row.bytes > 4 << 20 {
            return Err(Error::Limit);
        }
        if row.sha256.len() != 64
            || !row.sha256.is_ascii()
            || self
                .sha256
                .iter()
                .enumerate()
                .any(|(i, byte)| u8::from_str_radix(&row.sha256[i * 2..i * 2 + 2], 16) != Ok(*byte))
        {
            return Err(Error::Changed);
        }
        tx.commit()?;
        Ok((service, row))
    }
}

struct Check<'a, A> {
    state: &'a DaemonState,
    auth: &'a A,
    approval: &'a ApprovedRead,
    path: &'a Path,
}

impl<A: ReadAuthority> PairAuthority for Check<'_, A> {
    fn paired_key(&self, pair: &Pairing) -> Option<&Digest> {
        if pair != &self.approval.pair {
            return None;
        }
        self.auth.paired_key(pair)
    }
}

impl<A: ReadAuthority> PreviewAuthority for Check<'_, A> {
    fn permitted(&self, pair: &Pairing, file: &Path) -> bool {
        pair == &self.approval.pair
            && file == self.path
            && self.approval.current(self.state, self.auth).is_ok()
    }
}

/// Keep one pool per host so all devices share the snapshot budget.
pub struct Host {
    state: DaemonState,
    previews: Previews,
}

impl Host {
    pub fn new(state: DaemonState) -> Self {
        Self {
            state,
            previews: Previews::default(),
        }
    }

    /// Resolve an opaque ID in the host's bound library. No client path,
    /// media type or conversation binding participates in resolution.
    // spec[impl files.preview.host-reference]
    pub fn issue(
        &mut self,
        auth: &impl ReadAuthority,
        pair: &Pairing,
        id: &FileId,
        now: u64,
    ) -> Result<Reference> {
        let approval = auth.approved_read(pair, id).ok_or(Error::Denied)?;
        if &approval.pair != pair || &approval.file != id {
            return Err(Error::Denied);
        }
        let (service, row) = approval.current(&self.state, auth)?;
        let (_, path) = service.library.read(&row)?;
        let check = Check {
            state: &self.state,
            auth,
            approval: &approval,
            path: &path,
        };
        let ticket = self.previews.mint_verified(
            &check,
            *pair,
            &path,
            approval.kind,
            approval.sha256,
            now,
        )?;
        Ok(Reference {
            ticket,
            approval,
            path,
        })
    }

    /// Bind range and cache validation to the *current connection's* pairing.
    /// The authenticated session clock must also advance on a cache hit.
    pub fn transport<'a>(
        &'a mut self,
        auth: &'a impl ReadAuthority,
        pair: &Pairing,
        reference: &'a Reference,
        clock: impl Fn() -> u64 + 'a,
    ) -> Result<impl PreviewTransport + 'a> {
        if pair != reference.ticket.pairing() {
            return Err(Error::Denied);
        }
        Ok(Transport {
            previews: &mut self.previews,
            ticket: &reference.ticket,
            check: Check {
                state: &self.state,
                auth,
                approval: &reference.approval,
                path: &reference.path,
            },
            clock,
        })
    }

    pub fn expire(&mut self, now: u64) {
        self.previews.expire(now);
    }

    pub fn revoke(&mut self, pair: &Pairing) {
        self.previews.revoke(pair);
    }

    pub fn revoke_link(&mut self, host: Digest, peer: Digest) {
        self.previews.revoke_link(host, peer);
    }
}

struct Transport<'a, A, C> {
    previews: &'a mut Previews,
    ticket: &'a PreviewTicket,
    check: Check<'a, A>,
    clock: C,
}

// spec[impl files.preview.range-encrypted]
impl<A: ReadAuthority, C: Fn() -> u64> PreviewTransport for Transport<'_, A, C> {
    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn validate(&mut self, ticket: &PreviewTicket) -> Result<()> {
        if ticket != self.ticket {
            return Err(Error::Denied);
        }
        self.previews.validate(&self.check, ticket, self.now())
    }

    fn range(&mut self, ticket: &PreviewTicket, index: usize) -> Result<PreviewBlock> {
        if ticket != self.ticket {
            return Err(Error::Denied);
        }
        self.previews.range(&self.check, ticket, index, self.now())
    }
}
