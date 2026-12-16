// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A local stage, a committed object graph, a signed local reference, and
//! its authenticated echo can each survive a crash independently.

use super::{
    Anchor, CacheState, Client, Error, Field, FileId, Origin, Reference, Result, Sender, hex,
    http::{FilesHttp, RelayHttp, decode},
    sync::JournalSync,
};
use vapor_store::sealed::Writer;
use zeroize::Zeroizing;

/// Retain the opaque key when retrying. The encrypted destination preserves
/// the same key across a change of transfer during key rotation.
pub struct StagedFile {
    pub key: String,
    pub anchor: Anchor,
}

/// Delivery records an authenticated journal echo. Offline availability
/// means that the complete replica verified here on this check.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Delivery {
    pub key: String,
    pub delivered: bool,
    pub offline: bool,
}

fn manifest(key: &str) -> Result<Field> {
    decode::<32>(key)?;
    Ok(Field {
        namespace: "personal".into(),
        table_name: "file".into(),
        pk: key.into(),
        col_name: "manifest".into(),
        col_hlc: String::new(),
        blob_refs: vec![],
    })
}

impl Client<'_> {
    fn file_access(&self) -> Result<()> {
        if !self.reader.legacy_ended() || self.current().is_none() {
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// Seal one admitted file offline. No request is made until send_file.
    // spec[impl files.sync.only-vapor-files]
    // spec[impl files.sync.encrypted-blocks+2]
    pub fn stage_file(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        id: &FileId,
        now_ms: u64,
    ) -> Result<StagedFile> {
        self.file_access()?;
        self.check_writer(writer)?;
        self.origin_current(origin).ok_or(Error::Denied)?;
        let sender = Sender {
            client: self,
            origin,
            prior: None,
            review: None,
        };
        let anchor = self.cache.stage_by_transfer(
            &sender,
            origin.library,
            origin.source,
            id,
            |transfer| {
                let mut field = manifest(&hex(transfer))?;
                field.col_hlc = self
                    .db
                    .sealed_next_stamp(writer, now_ms)
                    .map_err(|_| Error::Storage)?;
                field
                    .validate(&writer.author())
                    .map_err(|_| Error::Invalid)?;
                serde_json::to_vec(&field)
                    .map(Zeroizing::new)
                    .map_err(|_| Error::Invalid)
            },
        )?;
        Ok(StagedFile {
            key: hex(anchor.transfer),
            anchor,
        })
    }

    /// Verify the local encrypted destination even for a linked transfer.
    /// A lookup key alone cannot authorize another upload.
    pub fn retry_file(&self, origin: Origin<'_>, key: &str) -> Result<Anchor> {
        self.file_access()?;
        let sender = Sender {
            client: self,
            origin,
            prior: None,
            review: None,
        };
        let anchor = self.cache.upload_for(&sender, decode(key)?)?;
        if self.upload_target(origin, &anchor)?.pk != key {
            return Err(Error::Changed);
        }
        Ok(anchor)
    }

    pub(super) fn file(&self, key: &str) -> Result<Reference> {
        self.file_access()?;
        self.resolve(&manifest(key)?)
    }

    pub(super) fn delivered(&self, reference: &Reference) -> Result<bool> {
        self.file_access()?;
        self.db
            .sealed_delivered(self.reader, &reference.item)
            .map_err(|_| Error::Denied)
    }

    fn delivery(&self, reference: &Reference) -> Result<Delivery> {
        let state = self.status(reference)?;
        let delivered = self.delivered(reference)?;
        self.grant(reference)?;
        Ok(Delivery {
            key: reference.field().pk.clone(),
            delivered,
            offline: matches!(state, CacheState::Published | CacheState::Ready { .. }),
        })
    }

    /// Inspect a signed file by key, without contacting a peer or relay.
    pub fn file_status(&self, key: &str) -> Result<Delivery> {
        self.delivery(&self.file(key)?)
    }

    /// Inspect a transfer from pending_after, including an unsigned stage.
    /// Until signing, the original library holds the local file. The replica
    /// cannot be opened through its key yet.
    pub fn upload_status(&self, origin: Origin<'_>, anchor: &Anchor) -> Result<Delivery> {
        self.file_upload_status(origin, anchor)?
            .ok_or(Error::Invalid)
    }

    pub(super) fn file_upload_status(
        &self,
        origin: Origin<'_>,
        anchor: &Anchor,
    ) -> Result<Option<Delivery>> {
        self.file_access()?;
        let Some(field) = self.file_target(origin, anchor)? else {
            return Ok(None);
        };
        match self.resolve(&field) {
            Ok(reference) if reference.anchor() == anchor => self.delivery(&reference),
            Ok(_) => Err(Error::Changed),
            Err(Error::Incomplete) => Ok(Delivery {
                key: field.pk,
                delivered: false,
                offline: false,
            }),
            Err(error) => Err(error),
        }
        .map(Some)
    }

    /// Publish this transfer and reconcile one journal turn. Reuse the same
    /// anchor after an interruption. If a writer has an earlier pending edit,
    /// send that edit first and retry. A later edit stays queued.
    // spec[impl crypto.sync.opaque-keys-and-blobs]
    pub fn send_file(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        anchor: &Anchor,
        http: &mut impl RelayHttp,
        now_ms: u64,
    ) -> Result<Delivery> {
        self.file_access()?;
        self.check_writer(writer)?;
        let target = self.upload_target(origin, anchor)?;
        let mut files = FilesHttp::new(http, anchor, self.reader, self.db)?;
        let item = self.publish(origin, writer, anchor, &mut files)?;
        let current = || {
            if self.upload_target(origin, anchor)? != target || self.resolve(&target)?.item != item
            {
                return Err(Error::Changed);
            }
            Ok(())
        };
        current()?;
        JournalSync::send_file(self, writer, &item, http, now_ms, current)?;
        self.upload_status(origin, anchor)
    }
}
