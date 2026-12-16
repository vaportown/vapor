// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Only a digest of sealed bytes may escape the encrypted companion. The
//! destination and stamp survive lost acknowledgements in the local cache.

use super::*;
use serde::{Deserialize, Serialize};
use vapor_store::sealed::Writer;

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Record {
    AttachedV1 {
        anchor: Anchor,
    },
    RetiredV1 {
        anchor: Anchor,
        cycle: i64,
        prior: String,
    },
}

/// The review digest stays inside the local encrypted destination. Only the
/// replacement anchor and its field are published.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Target {
    Edit(Field),
    Reissue { field: Field, reviewed: String },
}

impl Target {
    fn decode(bytes: &[u8]) -> Result<(Field, Option<String>)> {
        let target: Self = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
        Ok(match target {
            Self::Edit(field) => (field, None),
            Self::Reissue { field, reviewed } => (field, Some(reviewed)),
        })
    }
}

/// An opaque pointer to the signed tombstone. The relay must independently
/// verify its exact witness, retained references, notice, and device receipts.
pub struct Retirement {
    pub transfer: Digest,
    pub root: Digest,
    pub witness: String,
}

fn destination(field: &Field, author: &str) -> Result<()> {
    if !field.blob_refs.is_empty() || !matches!(field.col_name.as_str(), "manifest" | "attachment")
    {
        return Err(Error::Invalid);
    }
    field.validate(author).map_err(|_| Error::Invalid)
}

struct Live<'a>(&'a Client<'a>, Option<(&'a Anchor, Zeroizing<Digest>)>);
impl Authority for Live<'_> {
    fn current(&self) -> Option<(Epoch, &Digest)> {
        self.0.current()
    }
    fn historical(&self, anchor: &Anchor) -> Option<&Digest> {
        let (prior, key) = self.1.as_ref()?;
        (*prior == anchor).then_some(key)
    }
}

fn attached(anchor: &Anchor) -> Result<Zeroizing<Vec<u8>>> {
    serde_json::to_vec(&Record::AttachedV1 { anchor: *anchor })
        .map(Zeroizing::new)
        .map_err(|_| Error::Invalid)
}

impl Client<'_> {
    pub(super) fn check_writer(&self, writer: &Writer<'_>) -> Result<()> {
        self.current().ok_or(Error::Denied)?;
        if writer.author() != self.reader.author() || writer.head() != self.reader.head() {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub fn pending(&self) -> Result<Vec<Anchor>> {
        self.pending_after(None)
    }
    /// Find up to 64 unfinished transfers in this group across key rotations.
    pub fn pending_after(&self, after: Option<Digest>) -> Result<Vec<Anchor>> {
        self.cache.pending_after(&Live(self, None), after)
    }

    /// Recover an unlinked upload after rotation without sending any bytes.
    /// Keep the original field stamp. A signed edit requires journal recovery.
    pub fn restage(&self, origin: Origin<'_>, prior: &Anchor) -> Result<Anchor> {
        self.restage_pending(origin, prior, None)
    }

    /// Carry an unfinished upload through a further rotation, including a
    /// reviewed replacement that has yet to reach the signed journal.
    pub fn restage_for_writer(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        prior: &Anchor,
    ) -> Result<Anchor> {
        self.check_writer(writer)?;
        self.restage_pending(origin, prior, Some(writer))
    }

    fn restage_pending(
        &self,
        origin: Origin<'_>,
        prior: &Anchor,
        writer: Option<&Writer<'_>>,
    ) -> Result<Anchor> {
        self.current().ok_or(Error::Denied)?;
        if prior.epoch == self.epoch || prior.epoch.group != self.epoch.group {
            return Err(Error::Denied);
        }
        let key = self
            .reader
            .file_key(prior.epoch.group, prior.epoch.epoch)
            .map_err(|_| Error::Denied)?;
        let sender = Sender {
            client: self,
            origin,
            prior: Some((prior, key)),
            review: None,
        };
        self.cache
            .restage(&sender, origin.library, origin.source, prior, |bytes| {
                let (field, reviewed) = Target::decode(bytes)?;
                destination(&field, &self.reader.author())?;
                if let Some(digest) = reviewed {
                    let source =
                        self.approved_source(writer.ok_or(Error::Denied)?, &field, &digest)?;
                    let file = self.metadata(&source)?;
                    if !sender.may_publish_version(&file) {
                        return Err(Error::Denied);
                    }
                    return Ok(());
                }
                let winner = self
                    .db
                    .sealed_winner(self.reader, &field)
                    .map_err(|_| Error::Denied)?;
                if winner.is_some_and(|item| item.field.col_hlc >= field.col_hlc) {
                    return Err(Error::Changed);
                }
                Ok(())
            })
    }

    fn approved_source(
        &self,
        writer: &Writer<'_>,
        field: &Field,
        digest: &str,
    ) -> Result<Reference> {
        let prior = self
            .db
            .sealed_reissue_source(writer, digest)
            .map_err(|_| Error::Changed)?;
        let source = self.resolve(field)?;
        let mut expected = prior.field.clone();
        expected.blob_refs.clear();
        expected.col_hlc.clone_from(&field.col_hlc);
        // Enrollment can change the verified head without rotating the
        // wrapping key. sealed_reissue_source checks that head and both authors.
        if prior != source.item || expected != *field || field.col_hlc <= prior.field.col_hlc {
            return Err(Error::Changed);
        }
        Ok(source)
    }

    /// After explicit review, prepare a pending attachment for a different
    /// current writer. A retiring field cannot produce a Reference.
    pub fn prepare_reissue(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        reviewed: &Reference,
        stamp: &str,
    ) -> Result<Anchor> {
        self.check_writer(writer)?;
        let mut field = reviewed.field().clone();
        field.blob_refs.clear();
        field.col_hlc = stamp.to_owned();
        destination(&field, &writer.author())?;
        let digest = reviewed.item.hash();
        let source = self.approved_source(writer, &field, &digest)?;
        if source.anchor != reviewed.anchor || source.item != reviewed.item {
            return Err(Error::Changed);
        }
        let file = self.metadata(&source)?;
        let prior = source.anchor();
        let key = self
            .reader
            .file_key(prior.epoch.group, prior.epoch.epoch)
            .map_err(|_| Error::Denied)?;
        let sender = Sender {
            client: self,
            origin,
            prior: Some((prior, key)),
            review: Some(Review {
                writer,
                digest: &digest,
                file: &file,
            }),
        };
        let target = Target::Reissue {
            field,
            reviewed: digest.clone(),
        };
        let encoded = Zeroizing::new(serde_json::to_vec(&target).map_err(|_| Error::Invalid)?);
        self.cache.stage_replacement(
            &sender,
            origin.library,
            origin.source,
            prior,
            Some(&encoded),
            |bytes| {
                let (mut old, _) = Target::decode(bytes)?;
                destination(&old, &source.item.author)?;
                old.blob_refs.push(hex(prior.root));
                if old != source.item.field {
                    return Err(Error::Changed);
                }
                Ok(())
            },
        )
    }
    pub fn prepare(&self, origin: Origin<'_>, id: &FileId, target: &Field) -> Result<Anchor> {
        destination(target, &self.reader.author())?;
        let encoded = Zeroizing::new(serde_json::to_vec(target).map_err(|_| Error::Invalid)?);
        self.cache.stage_for(
            &Sender {
                client: self,
                origin,
                prior: None,
                review: None,
            },
            origin.library,
            origin.source,
            id,
            &encoded,
        )
    }

    pub(super) fn upload_target(&self, origin: Origin<'_>, anchor: &Anchor) -> Result<Field> {
        self.file_target(origin, anchor)?.ok_or(Error::Invalid)
    }

    pub(super) fn file_target(&self, origin: Origin<'_>, anchor: &Anchor) -> Result<Option<Field>> {
        let field = self.attachment_target(origin, anchor)?;
        Ok((field.table_name == "file" && field.col_name == "manifest").then_some(field))
    }

    pub(super) fn attachment_target(&self, origin: Origin<'_>, anchor: &Anchor) -> Result<Field> {
        let bytes = self.cache.target(
            &Sender {
                client: self,
                origin,
                prior: None,
                review: None,
            },
            anchor,
        )?;
        let (field, _) = Target::decode(&bytes)?;
        destination(&field, &self.reader.author())?;
        Ok(field)
    }

    /// Repair a lost cache receipt offline, even after a key rotation or
    /// a newer edit. Only the journal's exact signed destination can finish
    /// this transfer. The journal's delivery cursor and outbox stay intact.
    // spec[impl crypto.sync.opaque-keys-and-blobs]
    pub fn reconcile_receipt(&self, anchor: &Anchor) -> Result<Option<Item>> {
        self.current().ok_or(Error::Denied)?;
        let prior = if anchor.epoch == self.epoch {
            None
        } else {
            let key = self
                .reader
                .file_key(anchor.epoch.group, anchor.epoch.epoch)
                .map_err(|_| Error::Denied)?;
            Some((anchor, key))
        };
        self.cache
            .recover_link(&Live(self, prior), anchor, |bytes| {
                let (mut field, reviewed) = Target::decode(bytes)?;
                destination(&field, &self.reader.author())?;
                field.blob_refs.push(hex(anchor.root));
                let item = self
                    .db
                    .sealed_attachment_receipt(
                        self.reader,
                        &field,
                        reviewed.as_deref(),
                        &attached(anchor)?,
                    )
                    .map_err(|_| Error::Changed)?;
                if item
                    .as_ref()
                    .is_some_and(|item| item.key_epoch != hex(anchor.epoch.epoch))
                {
                    return Err(Error::Invalid);
                }
                Ok(item)
            })
    }

    /// A committed remote graph is necessary before the field can become
    /// visible. Replay the same destination on a crash between local commits.
    // spec[impl crypto.sync.opaque-keys-and-blobs]
    pub fn publish(
        &self,
        origin: Origin<'_>,
        writer: &Writer<'_>,
        anchor: &Anchor,
        remote: &mut impl ObjectTransport,
    ) -> Result<Item> {
        self.check_writer(writer)?;
        if let Some(item) = self.reconcile_receipt(anchor)? {
            return Ok(item);
        }
        let sender = Sender {
            client: self,
            origin,
            prior: None,
            review: None,
        };
        let target = self.cache.target(&sender, anchor)?;
        let (mut field, reviewed) = Target::decode(&target)?;
        destination(&field, &writer.author())?;
        let body = attached(anchor)?;
        if let Some(digest) = reviewed.as_deref() {
            let source = self.approved_source(writer, &field, digest)?;
            let file = self.metadata(&source)?;
            let approved = Sender {
                client: self,
                origin,
                prior: None,
                review: Some(Review {
                    writer,
                    digest,
                    file: &file,
                }),
            };
            if !approved.may_publish_version(&file) {
                return Err(Error::Denied);
            }
            origin.library.read(&file)?;
            self.cache.verify_staged(&approved, anchor)?;
            self.cache.publish(&approved, anchor, remote)?;
        } else {
            self.cache.publish(&sender, anchor, remote)?;
        }
        field.blob_refs.push(hex(anchor.root));
        let meta = self.cache.metadata(&sender, anchor)?;
        if !sender.may_publish_version(&meta) {
            return Err(Error::Denied);
        }
        let edit = |sql: &vapor_store::sqlite_ffi::SqliteConn| {
            // This is the account's primary SQLite transaction. A deletion or
            // stricter placement racing the PUT must win before publication.
            let eligible = sql.query(
                "SELECT metadata FROM file_manifest WHERE id=?1 AND bytes=?2
              AND json_extract(metadata,'$.sha256')=?3 AND trash_cycle IS NULL AND purged_at IS NULL
              AND json_extract(metadata,'$.placement') IN ('all','on-open')",
                &[
                    meta.id.as_str().into(),
                    meta.bytes.into(),
                    meta.sha256.as_str().into(),
                ],
            )?;
            let source = eligible.first().and_then(|row| {
                serde_json::from_str::<vapor_files::manifest::FileMeta>(&row.get_string(0)).ok()
            });
            if !source.is_some_and(|source| meta.same_transfer(&source)) {
                return Err("File placement changed.".into());
            }
            Ok(())
        };
        let item = if let Some(digest) = reviewed {
            self.db
                .reissue_sealed_attachment(writer, &digest, field, &body, edit)
        } else {
            self.db.queue_sealed_edit(writer, field, &body, edit)
        }
        .map_err(|_| Error::Denied)?;
        self.cache.linked(&sender, anchor)?;
        Ok(item)
    }

    fn winner(&self, target: &Field) -> Result<(Item, Record)> {
        self.current().ok_or(Error::Denied)?;
        if !matches!(target.col_name.as_str(), "manifest" | "attachment") {
            return Err(Error::Invalid);
        }
        let item = self
            .db
            .sealed_winner(self.reader, target)
            .map_err(|_| Error::Denied)?
            .ok_or(Error::Incomplete)?;
        let body = self.reader.open(&item).map_err(|_| Error::Denied)?;
        let record = serde_json::from_slice(&body).map_err(|_| Error::Invalid)?;
        self.current().ok_or(Error::Denied)?;
        Ok((item, record))
    }

    pub fn resolve(&self, target: &Field) -> Result<Reference> {
        let (item, record) = self.winner(target)?;
        let Record::AttachedV1 { anchor } = record else {
            return Err(Error::Denied);
        };
        if item.group_id != hex(anchor.epoch.group)
            || item.key_epoch != hex(anchor.epoch.epoch)
            || item.field.blob_refs != [hex(anchor.root)]
        {
            return Err(Error::Invalid);
        }
        Ok(Reference { anchor, item })
    }

    /// This queues evidence only. It cannot purge a local file, retire a
    /// graph on the relay, or authorize another device to delete a copy.
    // spec[impl files.delete.through-trash]
    // spec[impl files.reference.revives]
    pub fn queue_retirement(
        &self,
        writer: &Writer<'_>,
        reference: &Reference,
        cycle: i64,
        stamp: &str,
    ) -> Result<Item> {
        self.check_writer(writer)?;
        let anchor = reference.anchor;
        if cycle <= 0
            || self.policy.role() != Role::Desktop
            || reference.item.author != writer.author()
            || !self.policy.retirement_authorized(&anchor, cycle)
            || stamp <= reference.field().col_hlc.as_str()
        {
            return Err(Error::Denied);
        }
        let meta = self.metadata(reference)?;
        let prior = reference.item.hash();
        let mut field = reference.field().clone();
        field.col_hlc = stamp.to_owned();
        field.blob_refs.clear();
        destination(&field, &writer.author())?;
        let body = Zeroizing::new(
            serde_json::to_vec(&Record::RetiredV1 {
                anchor,
                cycle,
                prior: prior.clone(),
            })
            .map_err(|_| Error::Invalid)?,
        );
        self.db
            .queue_sealed_edit(writer, field.clone(), &body, |sql| {
                // queue_sealed_edit has tentatively inserted the new version.
                // The previous winner must match the exact version we examined.
                let rows = sql.query(
                    "SELECT digest FROM _vapor_sealed_valid WHERE namespace=?1
                AND table_name=?2 AND pk=?3 AND col_name=?4 AND col_hlc<>?5
                ORDER BY col_hlc DESC LIMIT 1",
                    &[
                        field.namespace.as_str().into(),
                        field.table_name.as_str().into(),
                        field.pk.as_str().into(),
                        field.col_name.as_str().into(),
                        stamp.into(),
                    ],
                )?;
                if !rows.first().is_some_and(|row| row.get_string(0) == prior) {
                    return Err("File reference changed.".into());
                }
                let ready = sql.query(
                    include_str!("retirement.sql"),
                    &[
                        meta.id.as_str().into(),
                        cycle.into(),
                        meta.sha256.as_str().into(),
                        meta.bytes.into(),
                    ],
                )?;
                if ready.is_empty() {
                    return Err("File removal is pending.".into());
                }
                Ok(())
            })
            .map_err(|_| Error::Denied)
    }

    pub fn retirement(&self, target: &Field) -> Result<Retirement> {
        let (item, record) = self.winner(target)?;
        let Record::RetiredV1 {
            anchor,
            cycle,
            prior,
        } = record
        else {
            return Err(Error::Incomplete);
        };
        let previous = self
            .db
            .sealed_predecessor(self.reader, &item)
            .map_err(|_| Error::Denied)?
            .ok_or(Error::Incomplete)?;
        let body = self.reader.open(&previous).map_err(|_| Error::Denied)?;
        let Record::AttachedV1 { anchor: old } =
            serde_json::from_slice(&body).map_err(|_| Error::Invalid)?
        else {
            return Err(Error::Denied);
        };
        if cycle <= 0
            || old != anchor
            || previous.hash() != prior
            || previous.author != item.author
            || previous.group_id != hex(anchor.epoch.group)
            || previous.key_epoch != hex(anchor.epoch.epoch)
            || previous.field.blob_refs != [hex(anchor.root)]
            || previous.field.namespace != item.field.namespace
            || previous.field.table_name != item.field.table_name
            || previous.field.pk != item.field.pk
            || previous.field.col_name != item.field.col_name
            || previous.field.col_hlc >= item.field.col_hlc
            || !item.field.blob_refs.is_empty()
            || !self.policy.retirement_authorized(&anchor, cycle)
            || self
                .db
                .sealed_predecessor(self.reader, &item)
                .map_err(|_| Error::Denied)?
                .as_ref()
                != Some(&previous)
        {
            return Err(Error::Denied);
        }
        Ok(Retirement {
            transfer: anchor.transfer,
            root: anchor.root,
            witness: item.hash(),
        })
    }
}
